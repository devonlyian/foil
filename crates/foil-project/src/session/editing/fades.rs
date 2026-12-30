use std::collections::{BTreeMap, HashMap, HashSet};

use super::{
    Clip, ClipAction, ClipId, CopiedPiece, Crossfade, EditError, EditSources, Session, SoundKind,
    Time,
};
use crate::session::fades::{COMP_FADE_TICKS, CrossfadeSpace, WavEdge, split_duration};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) enum FadeIntent<'a> {
    None,
    Paste(&'a [Crossfade]),
    Set {
        left: ClipId,
        right: ClipId,
        duration: u64,
    },
    Comp {
        track_count: usize,
    },
}

pub(super) struct FadePlacement {
    pub source: ClipId,
    pub id: ClipId,
    pub result: bool,
}

type Crossfades = Arc<[Crossfade]>;

#[derive(Debug, Clone, Default)]
pub(super) struct FadeChanges {
    pub crossfades: Option<(Crossfades, Crossfades)>,
    pub affected: Vec<ClipId>,
    pub hard_cuts: usize,
}

pub(super) fn copy_crossfades(session: &Session, pieces: &[CopiedPiece]) -> Vec<Crossfade> {
    if session.crossfades().is_empty() {
        return Vec::new();
    }
    let copied: HashMap<_, _> = pieces.iter().map(|piece| (piece.sound.id, piece)).collect();
    session
        .crossfades()
        .iter()
        .copied()
        .filter(|fade| {
            let Some((left, right)) = copied.get(&fade.left).zip(copied.get(&fade.right)) else {
                return false;
            };
            let (
                SoundKind::Wav {
                    source_start: a, ..
                },
                SoundKind::Wav {
                    source_start: b, ..
                },
            ) = (&left.sound.kind, &right.sound.kind)
            else {
                return false;
            };
            let (old_a, old_b) = session
                .fade_edges(fade.left, fade.right)
                .expect("stored crossfade boundary");
            a.ticks() + left.length == old_a.source_end
                && b.ticks() == old_b.source_start
                && left.length >= fade.before_ticks
                && right.length >= fade.after_ticks
        })
        .collect()
}

fn pair_key(fade: &Crossfade) -> (ClipId, ClipId) {
    fade.pair()
}

#[derive(Clone, Copy)]
struct Placement {
    edge: WavEdge,
    layer: u64,
    source: ClipId,
    copying: bool,
    comping: bool,
}

impl Placement {
    /// The higher clip of a stack is the one heard.
    fn priority(&self) -> (u64, u64, ClipId) {
        (self.layer, self.edge.start, self.edge.id)
    }
}

fn standalone_changes(
    before: &[(Arc<Clip>, f32)],
    after: &[(Arc<Clip>, f32)],
    placements: &[FadePlacement],
    action: ClipAction,
) -> Vec<ClipId> {
    let Some(first) = before.iter().position(|(clip, _)| {
        clip.fades()
            .is_some_and(|(a, b)| a != Time::ZERO || b != Time::ZERO)
    }) else {
        return Vec::new();
    };
    let mut lengths: HashMap<_, [Time; 2]> = HashMap::new();
    for placement in placements {
        if placement.result && matches!(action, ClipAction::Duplicate | ClipAction::Paste) {
            continue;
        }
        let ix = after
            .binary_search_by_key(&placement.id, |(clip, _)| clip.id())
            .expect("clip placement");
        if let Some((a, b)) = after[ix].0.fades() {
            let stored = lengths.entry(placement.source).or_default();
            stored[0] = stored[0].max(a);
            stored[1] = stored[1].max(b);
        }
    }
    before[first..]
        .iter()
        .filter_map(|(clip, _)| {
            let (a, b) = clip.fades()?;
            let [next_a, next_b] = lengths.get(&clip.id()).copied().unwrap_or_default();
            (next_a < a || next_b < b).then_some(clip.id())
        })
        .collect()
}

pub(super) fn reconcile(
    sources: &EditSources<'_>,
    action: ClipAction,
    intent: FadeIntent<'_>,
    before: &[(Arc<Clip>, f32)],
    after: &[(Arc<Clip>, f32)],
    placements: &[FadePlacement],
) -> Result<FadeChanges, EditError> {
    let session = sources.session;
    let previous = session.crossfades();
    let clipboard = match intent {
        FadeIntent::Paste(fades) => fades,
        _ => &[],
    };
    let mut changes = FadeChanges {
        affected: standalone_changes(before, after, placements, action),
        ..FadeChanges::default()
    };
    if previous.is_empty()
        && clipboard.is_empty()
        && matches!(intent, FadeIntent::None | FadeIntent::Paste(_))
    {
        return Ok(changes);
    }
    if before.is_empty() && after.is_empty() && !matches!(intent, FadeIntent::Set { .. }) {
        return Ok(changes);
    }

    let explicit = match intent {
        FadeIntent::Set {
            left,
            right,
            duration,
        } => Some(((left, right), duration)),
        _ => None,
    };
    let mut tracks: HashSet<_> = before
        .iter()
        .chain(after)
        .filter_map(|(clip, _)| clip.fades().map(|_| clip.channel()))
        .collect();
    if let Some(((left, _), _)) = explicit {
        tracks.insert(
            session
                .clip(left)
                .ok_or(EditError::CrossfadeBoundary)?
                .channel(),
        );
    }
    if tracks.is_empty() {
        return Ok(changes);
    }

    let map_edge = |clip: &Clip| WavEdge::new(clip, |id| sources.media(id), |id| sources.take(id));
    let mut final_clips = Vec::new();
    let mut replaced = before.iter().peekable();
    for clip in session.clips() {
        if replaced.next_if(|(old, _)| old.id() == clip.id()).is_none()
            && tracks.contains(&clip.channel())
            && let Some(edge) = map_edge(clip)
        {
            final_clips.push(Placement {
                edge,
                layer: clip.layer(),
                source: edge.id,
                copying: false,
                comping: false,
            });
        }
    }
    for placement in placements {
        let ix = after
            .binary_search_by_key(&placement.id, |(clip, _)| clip.id())
            .expect("clip placement");
        if let Some(edge) = map_edge(&after[ix].0) {
            final_clips.push(Placement {
                edge,
                layer: after[ix].0.layer(),
                source: placement.source,
                copying: placement.result
                    && matches!(action, ClipAction::Duplicate | ClipAction::Paste),
                comping: placement.result && action == ClipAction::Comp,
            });
        }
    }
    final_clips.sort_unstable_by_key(|out| (out.edge.track, out.edge.start));

    let mut explicit_edges = None;
    let mut remaining = Vec::new();
    let mut kept = HashSet::new();
    for &fade in previous {
        let clip = session.clip(fade.left).expect("crossfade clip exists");
        if !tracks.contains(&clip.channel()) {
            remaining.push(fade);
            kept.insert(fade.pair());
        }
    }
    let mut space = CrossfadeSpace::default();
    let mut auto = BTreeMap::<u64, Vec<(WavEdge, WavEdge)>>::new();
    // A clip joins at most one transition per side; an explicit request wins.
    let mut outgoing = HashSet::new();
    let mut incoming = HashSet::new();
    if let Some(((left, right), duration)) = explicit
        && duration != 0
    {
        outgoing.insert(left);
        incoming.insert(right);
    }
    // Stacked clips separate abutting neighbors, so look peers up by their boundary.
    let mut ends = Vec::new();
    if matches!(intent, FadeIntent::Comp { .. }) {
        ends = final_clips.clone();
        ends.sort_unstable_by_key(|out| (out.edge.track, out.edge.end));
    }
    let abutting = final_clips.iter().flat_map(|&left| {
        let boundary = (left.edge.track, left.edge.end);
        let first =
            final_clips.partition_point(|right| (right.edge.track, right.edge.start) < boundary);
        final_clips[first..]
            .iter()
            .take_while(move |right| (right.edge.track, right.edge.start) == boundary)
            .map(move |&right| (left, right))
    });
    for (left, right) in abutting {
        let (a, b) = (left.edge, right.edge);
        if explicit.is_some_and(|(pair, _)| pair == (a.id, b.id)) {
            explicit_edges = Some((a, b));
            continue;
        }
        if matches!(intent, FadeIntent::Comp { .. })
            && (left.comping || right.comping)
            && !a.continuous_source(b)
        {
            // Only the audible clip on each side takes the automatic transition.
            let boundary = (a.track, a.end);
            let ending = ends.partition_point(|out| (out.edge.track, out.edge.end) < boundary);
            let starting =
                final_clips.partition_point(|out| (out.edge.track, out.edge.start) < boundary);
            let hidden = ends[ending..]
                .iter()
                .take_while(|out| (out.edge.track, out.edge.end) == boundary)
                .any(|out| out.priority() > left.priority())
                || final_clips[starting..]
                    .iter()
                    .take_while(|out| (out.edge.track, out.edge.start) == boundary)
                    .any(|out| out.priority() > right.priority());
            if !hidden {
                auto.entry(a.end).or_default().push((a, b));
            }
        }
        if a.fade_out != 0 || b.fade_in != 0 || left.copying != right.copying {
            continue;
        }
        let copying = left.copying;
        let library = if copying && action == ClipAction::Paste {
            clipboard
        } else {
            previous
        };
        let old_pair = (left.source, right.source);
        let Ok(ix) = library.binary_search_by_key(&old_pair, pair_key) else {
            continue;
        };
        let original = library[ix];
        // Clipboard edges were already checked when the immutable selection was captured.
        if !(copying && action == ClipAction::Paste) {
            let (old_a, old_b) = session
                .fade_edges(left.source, right.source)
                .expect("stored crossfade boundary");
            if old_a.media != a.media
                || old_a.source_end != a.source_end
                || old_b.media != b.media
                || old_b.source_start != b.source_start
            {
                continue;
            }
        }
        let [before, after] = space.limits(a, b);
        if original.before_ticks > before
            || original.after_ticks > after
            || outgoing.contains(&a.id)
            || incoming.contains(&b.id)
        {
            continue;
        }
        outgoing.insert(a.id);
        incoming.insert(b.id);
        let fade = Crossfade {
            left: a.id,
            right: b.id,
            ..original
        };
        space.reserve(fade);
        remaining.push(fade);
        if !copying {
            kept.insert(old_pair);
        }
    }
    if let Some((pair, duration)) = explicit {
        let (a, b) = explicit_edges.ok_or(EditError::CrossfadeBoundary)?;
        if duration != 0 {
            let [before, after] = space.limits(a, b);
            let maximum = before + after;
            if duration > maximum {
                return Err(EditError::CrossfadeLimit {
                    maximum: Time::from_ticks(maximum),
                });
            }
            let [before_ticks, after_ticks] = split_duration(duration, [before, after]);
            remaining.push(Crossfade {
                left: pair.0,
                right: pair.1,
                before_ticks,
                after_ticks,
            });
            kept.insert(pair);
        }
    }
    if let FadeIntent::Comp { track_count } = intent {
        for edges in auto.into_values() {
            let [before, after] = edges
                .iter()
                .fold([u64::MAX; 2], |[before, after], &(a, b)| {
                    let [l, r] = if a.fade_out == 0 && b.fade_in == 0 {
                        space.limits(a, b)
                    } else {
                        [0, 0]
                    };
                    [before.min(l), after.min(r)]
                });
            let duration = if edges.len() == track_count {
                COMP_FADE_TICKS.min(before + after)
            } else {
                0
            };
            if duration == 0 {
                changes.hard_cuts += edges.len();
                continue;
            }
            let [before_ticks, after_ticks] = split_duration(duration, [before, after]);
            for (a, b) in edges {
                if !outgoing.insert(a.id) || !incoming.insert(b.id) {
                    continue;
                }
                let fade = Crossfade {
                    left: a.id,
                    right: b.id,
                    before_ticks,
                    after_ticks,
                };
                space.reserve(fade);
                remaining.push(fade);
            }
        }
    }
    changes.affected.extend(
        previous
            .iter()
            .filter(|fade| !kept.contains(&fade.pair()))
            .flat_map(|fade| [fade.left, fade.right]),
    );
    changes.affected.sort_unstable();
    changes.affected.dedup();
    remaining.sort_unstable_by_key(pair_key);
    if remaining != previous {
        changes.crossfades = Some((Arc::clone(&session.crossfades), remaining.into()));
    }
    Ok(changes)
}
