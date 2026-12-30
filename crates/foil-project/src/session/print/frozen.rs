//! What a frozen track set aside: everything its printed audio stands in for.

use std::{borrow::Cow, iter::once};

use super::*;
use crate::session::{
    midi::MidiTake,
    timing::{AudioPlacement, AudioTempo},
};

/// What a track plays and what processes it, apart from its place in the mix.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Content {
    pub instrument: Option<Instrument>,
    /// Whether overlapping clips of the track all play.
    pub play_overlaps: bool,
    /// How the audio follows the song tempo. The printed audio never does.
    pub tempo_mode: AudioTempo,
    pub inserts: Arc<[DeviceId]>,
    pub units: BTreeMap<Uuid, PluginState>,
    pub bypassed: BTreeSet<DeviceId>,
    /// The curves of the units.
    pub curves: BTreeMap<Param, automation::Envelope>,
    pub clips: Vec<Arc<Clip>>,
    /// The gain or velocity of each clip.
    pub values: BTreeMap<Param, f32>,
    pub takes: Vec<Take>,
    pub midi_takes: Vec<MidiTake>,
    pub crossfades: Vec<Crossfade>,
}

/// The clip that a freeze put in place of the original.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FirstPrint {
    pub clip: ClipId,
    pub media: MediaId,
    pub time: Range<Time>,
    pub name: Arc<str>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FrozenSource {
    /// A track ID that nothing else gets. Projects store the original under it.
    pub archive: ChannelId,
    pub print: FirstPrint,
    pub content: Content,
}

fn moved(clip: &Arc<Clip>, track: ChannelId) -> Arc<Clip> {
    if clip.channel == track {
        return Arc::clone(clip);
    }
    Arc::new(Clip {
        channel: track,
        ..Clip::clone(clip)
    })
}

impl Content {
    /// Gives the clips and takes to another track.
    pub fn belong_to(&mut self, track: ChannelId) {
        for clip in &mut self.clips {
            *clip = moved(clip, track);
        }
        for take in &mut self.takes {
            take.track = track;
        }
        for take in &mut self.midi_takes {
            take.track = track;
        }
    }

    pub fn media(&self) -> impl Iterator<Item = MediaId> {
        let clips = self.clips.iter().filter_map(|clip| match clip.material {
            Material::Wav(media) => Some(media),
            _ => None,
        });
        clips.chain(self.takes.iter().map(Take::media))
    }

    fn keys(&self) -> impl Iterator<Item = ChannelId> {
        self.units.values().filter_map(PluginState::sidechain)
    }

    /// Moves MIDI to where `tempo` plays it.
    fn retime(&mut self, tempo: &TempoMap) -> Result<(), EditError> {
        for clip in &mut self.clips {
            let Some(pulses) = clip.pulse_range() else {
                continue;
            };
            let span = midi::span(tempo, pulses.start, pulses.end - pulses.start)?;
            if clip.span != span {
                *clip = Arc::new(Clip {
                    span,
                    ..Clip::clone(clip)
                });
            }
        }
        Ok(())
    }

    /// Gives `other` the times that its song derived for the same placements, so that only what
    /// was set aside compares.
    fn align_times(&self, other: &mut Self) {
        for (own, clip) in self.clips.iter().zip(&mut other.clips) {
            let (
                ClipSpan::Wav {
                    time,
                    placement,
                    warp,
                    ..
                },
                ClipSpan::Wav {
                    time: their_time,
                    placement: theirs,
                    warp: their_warp,
                    ..
                },
            ) = (&own.span, &clip.span)
            else {
                continue;
            };
            if placement != theirs || (time == their_time && warp == their_warp) {
                continue;
            }
            if let ClipSpan::Wav {
                time: their_time,
                warp: their_warp,
                ..
            } = &mut Arc::make_mut(clip).span
            {
                their_time.clone_from(time);
                their_warp.clone_from(warp);
            }
        }
        for (own, take) in self.takes.iter().zip(&mut other.takes) {
            if own.placement == take.placement {
                take.time.clone_from(&own.time);
                take.warp.clone_from(&own.warp);
            }
        }
    }

    fn check_tempo(&self, tempo: &TempoMap) -> Result<(), EditError> {
        let clips = self.clips.iter().filter_map(|clip| clip.pulse_range());
        for pulses in clips.chain(self.midi_takes.iter().map(MidiTake::pulse_range)) {
            midi::span(tempo, pulses.start, pulses.end - pulses.start)?;
        }
        let ends = self
            .curves
            .values()
            .filter_map(|curve| curve.points().last());
        for point in ends {
            tempo
                .time_at_pulse(point.pulse())
                .map_err(|_| EditError::InvalidMidi)?;
        }
        Ok(())
    }
}

impl FrozenSource {
    /// Every file the track still needs, to play or to come back.
    pub fn media(&self) -> impl Iterator<Item = MediaId> {
        once(self.print.media).chain(self.content.media())
    }

    pub fn is_instrument(&self) -> bool {
        self.content.instrument.is_some()
    }

    /// Whether both set the same original aside. `self` is timed by `tempo`.
    pub fn same_original(&self, other: &Self, tempo: &TempoMap) -> bool {
        let mut other = other.clone();
        self.content.align_times(&mut other.content);
        other.content.retime(tempo).is_ok() && *self == other
    }
}

impl Mix {
    pub(in crate::session) fn frozen_media(&self) -> impl Iterator<Item = MediaId> {
        self.frozen.values().flat_map(|frozen| frozen.media())
    }

    /// Whether a device has this ID, on a track or set aside.
    pub(in crate::session) fn knows_unit(&self, id: Uuid) -> bool {
        self.units.contains_key(&id)
            || self
                .frozen
                .values()
                .any(|frozen| frozen.content.units.contains_key(&id))
    }

    /// The frozen track whose original listens to this channel.
    pub(in crate::session) fn frozen_listener(&self, source: ChannelId) -> Option<ChannelId> {
        self.frozen
            .iter()
            .find(|(_, frozen)| frozen.content.keys().any(|key| key == source))
            .map(|(&owner, _)| owner)
    }

    pub(in crate::session) fn check_frozen_tempo(&self, tempo: &TempoMap) -> Result<(), EditError> {
        self.frozen
            .values()
            .try_for_each(|frozen| frozen.content.check_tempo(tempo))
    }

    /// The tempo has passed [`Self::check_frozen_tempo`].
    pub(in crate::session) fn retime_frozen(&mut self, tempo: &TempoMap) -> Result<(), EditError> {
        for frozen in self.frozen.values_mut() {
            Arc::make_mut(frozen).content.retime(tempo)?;
        }
        Ok(())
    }

    /// The channels and devices as routing has to allow them: with the original of every frozen
    /// track back in its place, so that unfreezing cannot close a loop.
    pub(in crate::session) fn routes<'a>(
        &'a self,
        channels: &'a [Channel],
    ) -> (Cow<'a, [Channel]>, Cow<'a, BTreeMap<Uuid, PluginState>>) {
        if self.frozen.is_empty() {
            return (Cow::Borrowed(channels), Cow::Borrowed(&self.units));
        }
        let mut channels = channels.to_vec();
        let mut units = self.units.clone();
        for channel in &mut channels {
            if let Some(frozen) = self.frozen.get(&channel.id) {
                channel.inserts = Arc::clone(&frozen.content.inserts);
                units.extend(
                    frozen
                        .content
                        .units
                        .iter()
                        .map(|(&id, unit)| (id, unit.clone())),
                );
            }
        }
        (Cow::Owned(channels), Cow::Owned(units))
    }
}

/// Splits off the rows that `take` picks, keeping the order of both parts.
fn split<T: Clone>(rows: &mut Arc<Vec<T>>, take: impl Fn(&T) -> bool) -> Vec<T> {
    if !rows.iter().any(&take) {
        return Vec::new();
    }
    let (taken, kept) = rows.iter().cloned().partition(take);
    *rows = Arc::new(kept);
    taken
}

fn join<T: Clone, K: Ord>(rows: &mut Arc<Vec<T>>, more: Vec<T>, key: impl Fn(&T) -> K) {
    if !more.is_empty() {
        let rows = Arc::make_mut(rows);
        rows.extend(more);
        rows.sort_by_key(key);
    }
}

impl Session {
    /// Takes everything but the mix off a track.
    pub(in crate::session) fn detach_content(&mut self, track: ChannelId) -> Content {
        let Some(ix) = self.channels.iter().position(|row| row.id == track) else {
            return Content::default();
        };
        let channel = &mut Arc::make_mut(&mut self.channels)[ix];
        let plugins: Vec<_> = channel.plugins().collect();
        let mut content = Content {
            instrument: channel.instrument.take(),
            play_overlaps: std::mem::take(&mut channel.play_overlaps),
            tempo_mode: std::mem::take(&mut channel.tempo_mode),
            inserts: std::mem::take(&mut channel.inserts),
            clips: split(&mut self.clips, |clip| clip.channel == track),
            takes: split(&mut self.takes, |take| take.track == track),
            midi_takes: split(&mut self.midi_takes, |take| take.track() == track),
            ..Content::default()
        };
        let mix = Arc::make_mut(&mut self.mix);
        for device in plugins {
            content.units.extend(mix.units.remove_entry(&device));
            for (address, envelope) in mix.take_device_curves(device) {
                content
                    .curves
                    .insert(Param::Plugin { device, address }, envelope);
            }
        }
        for &device in content.inserts.iter() {
            if mix.bypassed.remove(&(track, device)) {
                content.bypassed.insert(device);
            }
        }
        for clip in &content.clips {
            content
                .values
                .extend(mix.values.remove_entry(&clip.param()));
        }
        let has = |id| content.clips.iter().any(|clip| clip.id == id);
        let (taken, kept): (Vec<_>, Vec<_>) =
            self.crossfades.iter().partition(|fade| has(fade.left));
        if !taken.is_empty() {
            self.crossfades = kept.into();
            content.crossfades = taken;
        }
        content
    }

    /// Puts it back on `track`, which has none.
    pub(in crate::session) fn attach_content(&mut self, track: ChannelId, mut content: Content) {
        content.belong_to(track);
        if let Some(ix) = self.channels.iter().position(|row| row.id == track) {
            let channel = &mut Arc::make_mut(&mut self.channels)[ix];
            channel.instrument = content.instrument;
            channel.play_overlaps = content.play_overlaps;
            channel.tempo_mode = content.tempo_mode;
            channel.inserts = content.inserts;
        }
        let mix = Arc::make_mut(&mut self.mix);
        mix.units.extend(content.units);
        mix.envelopes.extend(content.curves);
        mix.values.extend(content.values);
        mix.bypassed
            .extend(content.bypassed.into_iter().map(|device| (track, device)));
        join(&mut self.clips, content.clips, |clip| clip.id);
        join(&mut self.takes, content.takes, Take::id);
        join(&mut self.midi_takes, content.midi_takes, MidiTake::id);
        if !content.crossfades.is_empty() {
            let mut fades = self.crossfades.to_vec();
            fades.extend(content.crossfades);
            fades.sort_unstable_by_key(|fade| fade.pair());
            self.crossfades = fades.into();
        }
    }

    pub(super) fn move_clips(&mut self, from: ChannelId, to: ChannelId) {
        for clip in Arc::make_mut(&mut self.clips) {
            if clip.channel == from {
                *clip = moved(clip, to);
            }
        }
    }

    /// Whether the track plays printed audio and keeps its original aside.
    pub fn is_frozen(&self, id: ChannelId) -> bool {
        self.mix.frozen.contains_key(&id)
    }

    /// Whether the original of a frozen track is an instrument.
    pub fn freezes_instrument(&self, id: ChannelId) -> bool {
        self.mix
            .frozen
            .get(&id)
            .is_some_and(|frozen| frozen.is_instrument())
    }

    /// Whether unfreezing has edits of the printed audio to keep, on a track of its own.
    pub fn keeps_frozen_edits(&self, id: ChannelId) -> bool {
        let Some(frozen) = self.mix.frozen.get(&id) else {
            return false;
        };
        let mut clips = self.clips.iter().filter(|clip| clip.channel == id);
        match (clips.next(), clips.next()) {
            (None, _) => false,
            (Some(clip), None) => !self.is_untouched(clip, &frozen.print),
            _ => true,
        }
    }

    fn is_untouched(&self, clip: &Clip, print: &FirstPrint) -> bool {
        clip.id == print.clip
            && clip.name == print.name
            && matches!(clip.material, Material::Wav(media) if media == print.media)
            && matches!(&clip.span, ClipSpan::Wav {
                time,
                placement,
                take: None,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
                ..
            } if *time == print.time && self.places_print(clip, placement, time))
            && self.value(clip.param()) == Some(0.)
            && !self
                .crossfades
                .iter()
                .any(|fade| [fade.left, fade.right].contains(&clip.id))
    }

    /// Whether the printed file still plays whole, unstretched and where the freeze put it.
    /// Switching the frozen track's tempo mode only changes how the start is anchored.
    fn places_print(&self, clip: &Clip, placement: &AudioPlacement, time: &Range<Time>) -> bool {
        let length = Time::from_ticks(time.end.ticks() - time.start.ticks());
        let mode = self.channel(clip.channel).map(Channel::tempo_mode);
        mode.and_then(|mode| {
            AudioPlacement::at(Time::ZERO..length, time.start, mode, &self.tempo).ok()
        })
        .is_some_and(|first| first == *placement)
    }

    /// The first frozen track whose original could not come back next to the rest of the song.
    pub(in crate::session) fn frozen_fault(&self) -> Option<ChannelId> {
        let mix = &self.mix;
        if mix.frozen.is_empty() {
            return None;
        }
        let mut archives = BTreeSet::new();
        let mut units = BTreeSet::new();
        let mut clips = HashSet::new();
        let mut takes = HashSet::new();
        let mut events = self
            .clips
            .iter()
            .flat_map(|clip| midi::event_ids(clip))
            .collect::<HashSet<_>>();
        let fault = mix.frozen.iter().find(|(owner, frozen)| {
            let owner = **owner;
            let content = &frozen.content;
            let bare = self
                .channel(owner)
                .is_some_and(|row| row.is_audio_track() && row.inserts.is_empty())
                && !self.takes.iter().any(|take| take.track == owner)
                && !self.midi_takes.iter().any(|take| take.track() == owner);
            let take_ids = || {
                let midi = content.midi_takes.iter().map(MidiTake::id);
                content.takes.iter().map(Take::id).chain(midi)
            };
            let own = |id| content.takes.iter().any(|take| take.id == id);
            // Nothing that plays can use a take that is set aside.
            let borrowed = || {
                let mut takes = self.clips.iter().filter_map(|clip| clip.take_id());
                takes.any(own)
            };
            !(bare
                && !borrowed()
                && self.channel(frozen.archive).is_none()
                && archives.insert(frozen.archive)
                && content
                    .units
                    .keys()
                    .all(|id| !mix.units.contains_key(id) && units.insert(*id))
                && content
                    .clips
                    .iter()
                    .all(|clip| self.clip(clip.id).is_none() && clips.insert(clip.id))
                && content
                    .clips
                    .iter()
                    .flat_map(|clip| midi::event_ids(clip))
                    .all(|id| events.insert(id))
                && content
                    .clips
                    .iter()
                    .filter_map(|clip| clip.take_id())
                    .all(own)
                && take_ids().all(|id| {
                    self.take(id).is_none() && self.midi_take(id).is_none() && takes.insert(id)
                })
                && frozen.media().all(|id| self.media(id).is_some()))
        });
        fault.map(|(&owner, _)| owner).or_else(|| {
            let (channels, units) = mix.routes(&self.channels);
            routing::route_cycle(&channels, &units)
                .and(mix.frozen.keys().next())
                .copied()
        })
    }
}

impl SongSnapshot {
    /// Whether the track plays printed audio and keeps its original aside.
    pub fn is_frozen(&self, id: ChannelId) -> bool {
        self.0.mix.frozen.contains_key(&id)
    }

    pub(crate) fn frozen(&self) -> &BTreeMap<ChannelId, Arc<FrozenSource>> {
        &self.0.mix.frozen
    }
}
