//! Which clips of one track are heard, and when.

use std::{collections::BTreeSet, ops::Range};

use crate::{TrackKind, TrackPlan};

/// One clip heard over an audible span.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Voice {
    /// Index into `TrackPlan::clips`.
    pub clip: usize,
    pub blend: Option<Blend>,
}

/// The crossfade a voice is inside of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Blend {
    /// Index into `TrackPlan::clips`; it sounds along with the voice.
    pub peer: usize,
    pub first: u64,
    pub end: u64,
    /// Whether the voice is the outgoing side.
    pub left: bool,
}

/// Layer, start tick and clip ID. The greatest covers the others.
type Priority = (u64, u64, u64);

struct Piece {
    priority: Priority,
    voice: Voice,
}

/// Visits, in order, every disjoint span in which `track` sounds, with the voices heard
/// throughout it. `at` maps song ticks to the caller's monotonic unit.
///
/// Without Play Overlaps only the highest clip is heard. A linked crossfade takes the
/// higher priority of its two clips, so a third clip hides both sides or neither.
pub(crate) fn audible_spans(
    track: &TrackPlan,
    at: impl Fn(u64) -> u64,
    mut visit: impl FnMut(Range<u64>, &[Voice]),
) {
    let priority = |ix: usize| {
        let clip = &track.clips[ix];
        (clip.layer, clip.range_ticks.start, clip.id)
    };
    // Incoming and outgoing crossfade of each clip.
    let mut blends = vec![[None::<Blend>; 2]; track.clips.len()];
    if track.kind == TrackKind::Audio {
        for (ix, clip) in track.clips.iter().enumerate() {
            let Some((right, [before, after])) = clip.fades.crossfade else {
                continue;
            };
            let boundary = clip.range_ticks.end;
            let (first, end) = (at(boundary - before), at(boundary + after));
            if first == end {
                continue;
            }
            // Clips are ordered by start and the incoming one starts at this one's end, so
            // clips under this one are skipped without walking them for every crossfade.
            let later = &track.clips[ix + 1..];
            let from = later.partition_point(|clip| clip.range_ticks.start < boundary);
            let peer = ix
                + 1
                + from
                + later[from..]
                    .iter()
                    .position(|clip| clip.id == right)
                    .expect("a validated crossfade has its incoming clip");
            blends[ix][1] = Some(Blend {
                peer,
                first,
                end,
                left: true,
            });
            blends[peer][0] = Some(Blend {
                peer: ix,
                first,
                end,
                left: false,
            });
        }
    }

    // Each clip splits into pieces of constant priority and blend.
    let mut pieces = Vec::with_capacity(track.clips.len());
    let mut edges = Vec::with_capacity(track.clips.len() * 2);
    for (ix, clip) in track.clips.iter().enumerate() {
        let (start, end) = (at(clip.range_ticks.start), at(clip.range_ticks.end));
        let [head, tail] = blends[ix];
        let head_end = head.map_or(start, |blend| blend.end.clamp(start, end));
        let tail_start = tail.map_or(end, |blend| blend.first.clamp(head_end, end));
        for (range, blend) in [
            (start..head_end, head),
            (head_end..tail_start, None),
            (tail_start..end, tail),
        ] {
            if range.is_empty() {
                continue;
            }
            edges.push((range.start, true, pieces.len()));
            edges.push((range.end, false, pieces.len()));
            pieces.push(Piece {
                priority: blend
                    .map_or(priority(ix), |blend| priority(ix).max(priority(blend.peer))),
                voice: Voice { clip: ix, blend },
            });
        }
    }
    // Ends sort before starts at the same position: ranges are half-open.
    edges.sort_unstable();

    let mut active = BTreeSet::new();
    let (mut voices, mut next) = (Vec::new(), Vec::new());
    let mut since = 0;
    for group in edges.chunk_by(|a, b| a.0 == b.0) {
        for &(_, starts, piece) in group {
            let key = (pieces[piece].priority, piece);
            if starts {
                active.insert(key);
            } else {
                active.remove(&key);
            }
        }
        next.clear();
        let heard = if track.play_overlaps { active.len() } else { 1 };
        next.extend(
            active
                .iter()
                .rev()
                .take(heard)
                .map(|&(_, piece)| pieces[piece].voice),
        );
        // A hidden clip's edge does not split what is heard.
        if next != voices {
            let position = group[0].0;
            if !voices.is_empty() {
                visit(since..position, &voices);
            }
            std::mem::swap(&mut voices, &mut next);
            since = position;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipPlan, ClipSource, FadePlan, MediaKey, SourceChannels};

    fn clip(id: u64, layer: u64, range: Range<u64>) -> ClipPlan {
        ClipPlan {
            id,
            layer,
            source: ClipSource::Wav {
                media: MediaKey {
                    id,
                    fingerprint: id,
                },
                channels: SourceChannels::Stereo,
                source_start_ticks: 0,
                source_duration_ticks: range.end - range.start,
                virtual_pcm: false,
            },
            range_ticks: range,
            fades: FadePlan::default(),
        }
    }

    fn spans(play_overlaps: bool, clips: Vec<ClipPlan>) -> Vec<(Range<u64>, Vec<usize>)> {
        let track = TrackPlan {
            id: 1,
            kind: TrackKind::Audio,
            play_overlaps,
            clips,
        };
        let mut spans = Vec::new();
        audible_spans(
            &track,
            |tick| tick,
            |range, voices| {
                spans.push((range, voices.iter().map(|voice| voice.clip).collect()));
            },
        );
        spans
    }

    #[test]
    fn tempo_map_covered_layers_return_at_the_exact_end_of_their_cover() {
        let stack = || vec![clip(1, 0, 0..100), clip(2, 1, 20..60), clip(3, 2, 30..40)];
        assert_eq!(
            spans(false, stack()),
            [
                (0..20, vec![0]),
                (20..30, vec![1]),
                (30..40, vec![2]),
                (40..60, vec![1]),
                (60..100, vec![0]),
            ]
        );
        assert_eq!(
            spans(true, stack()),
            [
                (0..20, vec![0]),
                (20..30, vec![1, 0]),
                (30..40, vec![2, 1, 0]),
                (40..60, vec![1, 0]),
                (60..100, vec![0]),
            ]
        );
    }

    #[test]
    fn tempo_map_equal_layers_prefer_the_later_start_then_the_greater_id() {
        assert_eq!(
            spans(false, vec![clip(1, 0, 0..50), clip(2, 0, 10..30)]),
            [(0..10, vec![0]), (10..30, vec![1]), (30..50, vec![0])]
        );
        assert_eq!(
            spans(false, vec![clip(9, 0, 0..50), clip(2, 0, 0..50)]),
            [(0..50, vec![0])]
        );
        // A clip hidden underneath does not split its cover.
        assert_eq!(
            spans(false, vec![clip(1, 1, 0..50), clip(2, 0, 10..30)]),
            [(0..50, vec![0])]
        );
    }

    #[test]
    fn tempo_map_review_a_crossfade_finds_its_peer_past_covered_and_tied_clips() {
        let mut left = clip(1, 1, 0..100);
        left.fades.crossfade = Some((4, [10, 10]));
        let clips = vec![
            left,
            clip(2, 0, 10..40),
            clip(3, 0, 100..105),
            clip(4, 1, 100..200),
        ];
        assert_eq!(
            spans(false, clips),
            [
                (0..90, vec![0]),
                (90..100, vec![0]),
                (100..110, vec![3]),
                (110..200, vec![3]),
            ]
        );
    }

    #[test]
    fn tempo_map_a_third_clip_hides_both_sides_of_a_crossfade() {
        let mut left = clip(1, 0, 0..50);
        left.fades.crossfade = Some((2, [10, 10]));
        let clips = vec![left, clip(3, 1, 45..55), clip(2, 0, 50..100)];
        assert_eq!(
            spans(false, clips),
            [
                (0..40, vec![0]),
                (40..45, vec![0]),
                (45..55, vec![1]),
                (55..60, vec![2]),
                (60..100, vec![2]),
            ]
        );
    }
}
