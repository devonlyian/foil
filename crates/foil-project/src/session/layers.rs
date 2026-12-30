use super::{
    Channel, Clip, ClipId, ClipSpan, Crossfade, EditError, MAX_SOURCE_TRACKS,
    MAX_WAV_VOICES_PER_TRACK,
};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Voice {
    layer: u64,
    start: u64,
    id: ClipId,
    count: usize,
}

#[derive(Default)]
struct Active {
    mix: bool,
    voices: BTreeSet<Voice>,
    sum: usize,
}

impl Active {
    fn count(&self) -> usize {
        if self.mix {
            self.sum
        } else {
            self.voices.last().map_or(0, |v| v.count)
        }
    }
}

/// Sweep half-open spans, with an extra voice only where the audible clip blends its peer.
pub(super) fn check_layers<'a>(
    channels: &[Channel],
    clips: impl Iterator<Item = &'a Clip>,
    fades: &[Crossfade],
) -> Result<(), EditError> {
    // With exclusive playback every track has at most one pair, even under a deep stack.
    if !channels.iter().any(Channel::play_overlaps) {
        return Ok(());
    }
    let mut active: HashMap<_, _> = channels
        .iter()
        .map(|channel| {
            (
                channel.id(),
                Active {
                    mix: channel.play_overlaps(),
                    ..Active::default()
                },
            )
        })
        .collect();
    let mut margins = HashMap::<ClipId, [u64; 2]>::with_capacity(fades.len());
    for fade in fades {
        margins.entry(fade.left).or_default()[1] = fade.before_ticks;
        margins.entry(fade.right).or_default()[0] = fade.after_ticks;
    }
    let mut peers = HashMap::with_capacity(margins.len());
    let mut edges = Vec::new();
    for clip in clips {
        let ClipSpan::Wav { time, layer, .. } = &clip.span else {
            continue;
        };
        let (start, end) = (time.start.ticks(), time.end.ticks());
        let [head, tail] = margins.get(&clip.id()).copied().unwrap_or_default();
        if end <= start || head > end - start || tail > end - start - head {
            return Err(EditError::FadeBounds);
        }
        let voice = Voice {
            layer: *layer,
            start,
            id: clip.id(),
            count: 1,
        };
        if margins.contains_key(&clip.id()) {
            peers.insert(clip.id(), (clip.channel(), voice));
        }
        if start + head < end - tail {
            edges.push((start + head, true, clip.channel(), voice));
            edges.push((end - tail, false, clip.channel(), voice));
        }
    }
    for fade in fades {
        let (Some(&(channel, left)), Some(&(_, right))) =
            (peers.get(&fade.left), peers.get(&fade.right))
        else {
            // A frozen track is checked separately from the active arrangement.
            continue;
        };
        let pair = Voice {
            count: 2,
            ..left.max(right)
        };
        let start = right
            .start
            .checked_sub(fade.before_ticks)
            .ok_or(EditError::FadeBounds)?;
        let end = right
            .start
            .checked_add(fade.after_ticks)
            .ok_or(EditError::FadeBounds)?;
        if start < end {
            edges.push((start, true, channel, pair));
            edges.push((end, false, channel, pair));
        }
    }
    // End edges precede start edges. Evaluate only once all simultaneous changes have landed:
    // removing an occluding clip early in the group can otherwise reveal a phantom crossfade.
    edges.sort_unstable();
    let mut total = 0;
    for (i, &(at, enter, id, voice)) in edges.iter().enumerate() {
        let track = active.get_mut(&id).ok_or(EditError::InvalidTarget(id))?;
        total -= track.count();
        if enter {
            if !track.voices.insert(voice) {
                return Err(EditError::Invalid);
            }
            track.sum += voice.count;
        } else {
            if !track.voices.remove(&voice) {
                return Err(EditError::Invalid);
            }
            track.sum -= voice.count;
        }
        let count = track.count();
        total += count;
        if count > MAX_WAV_VOICES_PER_TRACK
            || (total > 2 * MAX_SOURCE_TRACKS && edges.get(i + 1).is_none_or(|next| next.0 != at))
        {
            return Err(EditError::TooManyLayers(id));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{ChannelId, Material, MediaId, Time};

    fn track(id: u64) -> Channel {
        let mut track = Channel::plain(ChannelId::Track(id), "Audio".into());
        track.play_overlaps = true;
        track
    }
    fn clip(track: u64, id: u64, start: u64, end: u64) -> Clip {
        use crate::session::{AudioPlacement, AudioTempo, AudioWarp, TempoMap};
        let map = TempoMap::audio();
        let placement = AudioPlacement::at(
            Time::ZERO..Time::from_ticks(end - start),
            Time::from_ticks(start),
            AudioTempo::Fixed,
            &map,
        )
        .unwrap();
        Clip {
            id: ClipId::Project(id),
            channel: ChannelId::Track(track),
            name: "Take".into(),
            material: Material::Wav(MediaId(1)),
            volume: Vec::new(),
            muted: false,
            span: ClipSpan::Wav {
                time: Time::from_ticks(start)..Time::from_ticks(end),
                warp: AudioWarp::new(&placement, AudioTempo::Fixed, None, &map).unwrap(),
                placement,
                layer: id,
                rate_hz: 48_000,
                take: None,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
            },
        }
    }
    #[test]
    fn tempo_map_layer_limits_count_only_audible_sources_and_reject_the_extra_peer() {
        let mut channels = vec![track(1)];
        let mut clips: Vec<_> = (1..=32).map(|id| clip(1, id, 0, 9600)).collect();
        clips.push(clip(1, 33, 9600, 19200));
        assert_eq!(check_layers(&channels, clips.iter(), &[]), Ok(()));
        let fade = Crossfade {
            left: ClipId::Project(32),
            right: ClipId::Project(33),
            before_ticks: 1200,
            after_ticks: 1200,
        };
        assert_eq!(
            check_layers(&channels, clips.iter(), &[fade]),
            Err(EditError::TooManyLayers(ChannelId::Track(1)))
        );
        clips.push(clip(1, 34, 0, 19200));
        assert_eq!(
            check_layers(&channels, clips.iter(), &[]),
            Err(EditError::TooManyLayers(ChannelId::Track(1)))
        );
        channels[0].play_overlaps = false;
        channels.push(track(2));
        assert_eq!(check_layers(&channels, clips.iter(), &[fade]), Ok(()));
    }
    #[test]
    fn tempo_map_session_voice_limit_is_simultaneous_not_total() {
        let channels: Vec<_> = (1..=9).map(track).collect();
        let mut clips: Vec<_> = (0..256).map(|i| clip(i / 32 + 1, i + 1, 0, 9600)).collect();
        clips.push(clip(9, 257, 9600, 19200));
        assert_eq!(check_layers(&channels, clips.iter(), &[]), Ok(()));
        clips.push(clip(9, 258, 9000, 9600));
        assert_eq!(
            check_layers(&channels, clips.iter(), &[]),
            Err(EditError::TooManyLayers(ChannelId::Track(9)))
        );
    }
}
