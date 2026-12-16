use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use super::{
    ChannelId, Clip, ClipId, ClipSpan, EditError, Material, MediaId, MediaSource, Param, Session,
    Take, TakeId, TakeKind,
    import::{Names, next_id},
};
use crate::time::Time;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    Clips(Vec<ClipId>),
    Range {
        tracks: Vec<ChannelId>,
        time: Range<Time>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Start,
    End,
}

#[derive(Debug, Clone)]
pub enum Operation {
    Move {
        selection: Selection,
        at: Time,
        track: ChannelId,
    },
    Trim {
        clip: ClipId,
        edge: Edge,
        at: Time,
    },
    Split {
        clips: Vec<ClipId>,
        at: Time,
    },
    SplitRange {
        tracks: Vec<ChannelId>,
        time: Range<Time>,
    },
    Duplicate(Selection),
    Paste {
        content: Arc<ClipClipboard>,
        at: Time,
        track: ChannelId,
    },
    Delete(Selection),
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ClipEdit {
    origin: u64,
    base_revision: u64,
    operation: Operation,
}

impl ClipEdit {
    pub fn new(session: &Session, operation: Operation) -> Self {
        Self {
            origin: session.origin(),
            base_revision: session.revision(),
            operation,
        }
    }

    pub const fn origin(&self) -> u64 {
        self.origin
    }

    pub const fn base_revision(&self) -> u64 {
        self.base_revision
    }

    pub const fn operation(&self) -> &Operation {
        &self.operation
    }
}

/// An immutable snapshot of selected audio, independent of later changes to its clips.
#[derive(Debug)]
#[non_exhaustive]
pub struct ClipClipboard {
    origin: u64,
    width: u64,
    height: usize,
    rectangular: bool,
    pieces: Vec<CopiedPiece>,
}

impl ClipClipboard {
    pub fn can_paste(&self, session: &Session, track: ChannelId) -> bool {
        self.available_in(session)
            && session
                .channels()
                .iter()
                .filter(|channel| channel.id().is_source())
                .skip_while(|channel| channel.id() != track)
                .nth(self.height - 1)
                .is_some()
    }

    fn available_in(&self, session: &Session) -> bool {
        self.origin == session.origin()
            && self.pieces.iter().all(|piece| {
                session.media(piece.sound.media).is_some()
                    && piece.sound.take.is_none_or(|id| session.take(id).is_some())
            })
    }
}

#[derive(Debug)]
struct CopiedPiece {
    sound: Sound<Arc<str>>,
    row: usize,
    offset: u64,
    length: u64,
}

#[derive(Debug, Clone, Copy)]
struct Sound<N> {
    id: ClipId,
    name: N,
    media: MediaId,
    take: Option<TakeId>,
    gain: f32,
    source_start: Time,
}

impl<N> Sound<N> {
    fn with_name<M>(&self, name: M) -> Sound<M> {
        Sound {
            id: self.id,
            name,
            media: self.media,
            take: self.take,
            gain: self.gain,
            source_start: self.source_start,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    start: Time,
    end: Time,
}

impl Span {
    fn new(start: Time, end: Time) -> Result<Self, EditError> {
        if start >= end {
            return Err(EditError::ClipBounds);
        }
        Ok(Self { start, end })
    }

    fn starting(start: Time, length: u64) -> Result<Self, EditError> {
        Self::new(start, offset(start, i128::from(length))?)
    }

    fn len(self) -> u64 {
        self.end.ticks() - self.start.ticks()
    }

    fn intersection(self, other: Self) -> Option<Self> {
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        (start < end).then_some(Self { start, end })
    }

    fn range(self) -> Range<Time> {
        self.start..self.end
    }
}

fn difference(end: Time, start: Time) -> i128 {
    i128::from(end.ticks()) - i128::from(start.ticks())
}

fn offset(time: Time, ticks: i128) -> Result<Time, EditError> {
    u64::try_from(i128::from(time.ticks()) + ticks)
        .map(Time::from_ticks)
        .map_err(|_| EditError::ClipBounds)
}

struct EditSources<'a> {
    session: &'a Session,
    added_media: &'a [MediaSource],
    added_takes: &'a [Take],
}

impl<'a> EditSources<'a> {
    fn existing(session: &'a Session) -> Self {
        Self {
            session,
            added_media: &[],
            added_takes: &[],
        }
    }

    fn media(&self, id: MediaId) -> Option<&MediaSource> {
        self.session.media(id).or_else(|| {
            self.added_media
                .binary_search_by_key(&id, MediaSource::id)
                .ok()
                .map(|ix| &self.added_media[ix])
        })
    }

    fn take(&self, id: TakeId) -> Option<&Take> {
        self.session.take(id).or_else(|| {
            self.added_takes
                .binary_search_by_key(&id, Take::id)
                .ok()
                .map(|ix| &self.added_takes[ix])
        })
    }
}

#[derive(Clone, Copy)]
struct Piece<'a> {
    sound: Sound<&'a Arc<str>>,
    row: usize,
    time: Span,
}

impl Piece<'_> {
    fn slice(mut self, time: Span) -> Result<Self, EditError> {
        self.sound.source_start = offset(
            self.sound.source_start,
            difference(time.start, self.time.start),
        )?;
        self.time = time;
        Ok(self)
    }

    fn rate(self, sources: &EditSources<'_>) -> Result<u32, EditError> {
        let media = sources.media(self.sound.media).ok_or(EditError::Invalid)?;
        let source = media.fingerprint();
        let rate = source.rate_hz();
        let duration =
            Time::from_frames(source.total_frames(), rate).map_err(|_| EditError::Invalid)?;
        let source_end = offset(self.sound.source_start, i128::from(self.time.len()))?;
        if source_end > duration {
            return Err(EditError::ClipBounds);
        }
        if let Some(id) = self.sound.take {
            let take = sources.take(id).ok_or(EditError::Invalid)?;
            if take.media() != self.sound.media {
                return Err(EditError::Invalid);
            }
            let span = take.source_time_range();
            if self.sound.source_start < span.start || source_end > span.end {
                return Err(EditError::ClipBounds);
            }
        }
        let (min, max) = Param::ClipGain(self.sound.id).bounds();
        if !(min..=max).contains(&self.sound.gain) {
            return Err(EditError::Invalid);
        }
        Ok(rate)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    row: usize,
    column: usize,
}

#[derive(Debug)]
struct Entry {
    clip_index: usize,
    time: Span,
}

#[derive(Debug)]
struct Row {
    track: ChannelId,
    clips: Vec<Entry>,
}

/// A revision-bound index of the source tracks and their clip intervals.
#[derive(Debug)]
#[non_exhaustive]
pub struct EditBasis {
    origin: u64,
    revision: u64,
    rows: Vec<Row>,
    tracks: HashMap<ChannelId, usize>,
    ids: HashMap<ClipId, Position>,
}

#[derive(Clone, Copy)]
struct Layout {
    top: usize,
    height: usize,
    time: Span,
    rectangular: bool,
}

struct Picking {
    layout: Layout,
    hits: Vec<Hit>,
}

struct Hit {
    position: Position,
    time: Span,
}

impl Session {
    pub fn edit_basis(&self) -> EditBasis {
        let mut rows = Vec::new();
        let mut tracks = HashMap::new();
        for channel in self
            .channels()
            .iter()
            .filter(|channel| channel.id().is_source())
        {
            tracks.insert(channel.id(), rows.len());
            rows.push(Row {
                track: channel.id(),
                clips: Vec::new(),
            });
        }
        for (clip_index, clip) in self.clips().iter().enumerate() {
            if let (Material::Wav(_), Some(row), Some(time)) = (
                clip.material(),
                tracks.get(&clip.channel()),
                clip.time_range(),
            ) {
                rows[*row].clips.push(Entry {
                    clip_index,
                    time: Span {
                        start: time.start,
                        end: time.end,
                    },
                });
            }
        }
        let mut ids = HashMap::with_capacity(self.clips().len());
        for (row, entries) in rows.iter_mut().enumerate() {
            // Audio clips are stored by ID; their storage index breaks ties in the same order.
            entries
                .clips
                .sort_unstable_by_key(|entry| (entry.time.start, entry.clip_index));
            for (column, entry) in entries.clips.iter().enumerate() {
                ids.insert(
                    self.clips()[entry.clip_index].id(),
                    Position { row, column },
                );
            }
        }
        EditBasis {
            origin: self.origin(),
            revision: self.revision(),
            rows,
            tracks,
            ids,
        }
    }

    pub fn copy_clips(&self, selection: &Selection) -> Result<ClipClipboard, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        let basis = self.edit_basis();
        let Picking { layout, hits } = basis.pick(selection)?.with_audio()?;
        let mut pieces = Vec::with_capacity(hits.len());
        let sources = EditSources::existing(self);
        for hit in hits {
            let piece = basis.piece(self, hit.position)?.slice(hit.time)?;
            piece.rate(&sources)?;
            pieces.push(CopiedPiece {
                sound: piece.sound.with_name(Arc::clone(piece.sound.name)),
                row: piece.row - layout.top,
                offset: piece.time.start.ticks() - layout.time.start.ticks(),
                length: piece.time.len(),
            });
        }
        Ok(ClipClipboard {
            origin: self.origin(),
            width: layout.time.len(),
            height: layout.height,
            rectangular: layout.rectangular,
            pieces,
        })
    }
}

impl Picking {
    fn with_audio(self) -> Result<Self, EditError> {
        if self.hits.is_empty() {
            return Err(EditError::EmptySelection);
        }
        Ok(self)
    }
}

impl EditBasis {
    fn entry(&self, position: Position) -> &Entry {
        &self.rows[position.row].clips[position.column]
    }

    fn position(&self, id: ClipId) -> Result<Position, EditError> {
        self.ids.get(&id).copied().ok_or(EditError::Invalid)
    }

    fn piece<'a>(&self, session: &'a Session, position: Position) -> Result<Piece<'a>, EditError> {
        let entry = self.entry(position);
        let clip = &session.clips()[entry.clip_index];
        let (
            Material::Wav(media),
            ClipSpan::Wav {
                source_start, take, ..
            },
        ) = (&clip.material, &clip.span)
        else {
            return Err(EditError::Invalid);
        };
        Ok(Piece {
            sound: Sound {
                id: clip.id(),
                name: &clip.name,
                media: *media,
                take: *take,
                gain: session.value(clip.param()).ok_or(EditError::Invalid)?,
                source_start: *source_start,
            },
            row: position.row,
            time: entry.time,
        })
    }

    fn pick(&self, selection: &Selection) -> Result<Picking, EditError> {
        match selection {
            Selection::Clips(ids) => self.pick_clips(ids),
            Selection::Range { tracks, time } => self.pick_range(tracks, time),
        }
    }

    fn pick_clips(&self, ids: &[ClipId]) -> Result<Picking, EditError> {
        if ids.is_empty() {
            return Err(EditError::EmptySelection);
        }
        let mut hits = ids
            .iter()
            .map(|&id| {
                let position = self.position(id)?;
                Ok(Hit {
                    position,
                    time: self.entry(position).time,
                })
            })
            .collect::<Result<Vec<_>, EditError>>()?;
        hits.sort_unstable_by_key(|hit| hit.position);
        if hits
            .windows(2)
            .any(|pair| pair[0].position == pair[1].position)
        {
            return Err(EditError::Invalid);
        }
        let top = hits[0].position.row;
        let height = hits[hits.len() - 1].position.row - top + 1;
        let (start, end) = hits.iter().fold(
            (Time::from_ticks(u64::MAX), Time::ZERO),
            |(start, end), hit| (start.min(hit.time.start), end.max(hit.time.end)),
        );
        Ok(Picking {
            layout: Layout {
                top,
                height,
                time: Span::new(start, end)?,
                rectangular: false,
            },
            hits,
        })
    }

    fn pick_range(&self, tracks: &[ChannelId], time: &Range<Time>) -> Result<Picking, EditError> {
        let first = tracks.first().ok_or(EditError::TrackBounds)?;
        let Some(top) = self.track(*first, tracks.len()).ok().filter(|&top| {
            tracks.iter().copied().eq(self.rows[top..top + tracks.len()]
                .iter()
                .map(|row| row.track))
        }) else {
            let mut unique = HashSet::with_capacity(tracks.len());
            return Err(if tracks.iter().all(|id| unique.insert(id)) {
                EditError::TrackBounds
            } else {
                EditError::Invalid
            });
        };
        let time = Span::new(time.start, time.end)?;
        let mut hits = Vec::new();
        self.intersections(
            (top..top + tracks.len()).map(|row| (row, time)),
            |position, time| {
                hits.push(Hit { position, time });
            },
        );
        Ok(Picking {
            layout: Layout {
                top,
                height: tracks.len(),
                time,
                rectangular: true,
            },
            hits,
        })
    }

    fn track(&self, id: ChannelId, height: usize) -> Result<usize, EditError> {
        self.tracks
            .get(&id)
            .copied()
            .filter(|&index| height <= self.rows.len() - index)
            .ok_or(EditError::TrackBounds)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClipPreview {
    destination_range: Option<Selection>,
    destinations: Vec<(ChannelId, Range<Time>)>,
    replaced: Vec<(ChannelId, Range<Time>)>,
    replacement_count: usize,
    changed: bool,
}

impl ClipPreview {
    /// The full replacement rectangle, including silence and empty tracks.
    pub fn destination_range(&self) -> Option<&Selection> {
        self.destination_range.as_ref()
    }

    pub fn destinations(&self) -> &[(ChannelId, Range<Time>)] {
        &self.destinations
    }

    pub fn replaced(&self) -> &[(ChannelId, Range<Time>)] {
        &self.replaced
    }

    pub const fn replacement_count(&self) -> usize {
        self.replacement_count
    }

    pub const fn is_empty(&self) -> bool {
        !self.changed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipAction {
    Move,
    Trim,
    Split,
    SplitRange,
    Duplicate,
    Paste,
    Delete,
    Record,
    Comp,
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ClipDelta {
    action: ClipAction,
    before: Vec<(Arc<Clip>, f32)>,
    after: Vec<(Arc<Clip>, f32)>,
    before_end: Time,
    after_end: Time,
    next_clip: u64,
    input_ids: Vec<ClipId>,
    result_ids: Vec<ClipId>,
    input_range: Option<Selection>,
    result_range: Option<Selection>,
    replacement_count: usize,
}

impl ClipDelta {
    pub const fn action(&self) -> ClipAction {
        self.action
    }

    pub fn before(&self) -> &[(Arc<Clip>, f32)] {
        &self.before
    }

    pub fn after(&self) -> &[(Arc<Clip>, f32)] {
        &self.after
    }

    pub fn input_ids(&self) -> &[ClipId] {
        &self.input_ids
    }

    pub fn result_ids(&self) -> &[ClipId] {
        &self.result_ids
    }

    pub const fn input_range(&self) -> Option<&Selection> {
        self.input_range.as_ref()
    }

    pub const fn result_range(&self) -> Option<&Selection> {
        self.result_range.as_ref()
    }

    pub const fn replacement_count(&self) -> usize {
        self.replacement_count
    }
}

struct Output<'a> {
    piece: Piece<'a>,
    keep_id: bool,
    result: bool,
}

struct Plan<'a> {
    action: ClipAction,
    originals: Vec<Position>,
    outputs: Vec<Output<'a>>,
    // Positive intersections with destination masks, excluding source removals.
    replaced: Vec<(Position, Span)>,
    input_ids: Vec<ClipId>,
    aligned_results: Vec<(usize, Time, ClipId)>,
    input_range: Option<Layout>,
    result_range: Option<Layout>,
}

impl<'a> Plan<'a> {
    fn new(action: ClipAction) -> Self {
        Self {
            action,
            originals: Vec::new(),
            outputs: Vec::new(),
            replaced: Vec::new(),
            input_ids: Vec::new(),
            aligned_results: Vec::new(),
            input_range: None,
            result_range: None,
        }
    }

    fn is_empty(&self) -> bool {
        self.originals.is_empty() && self.outputs.is_empty()
    }

    fn replacement_count(&self) -> usize {
        self.replaced.chunk_by(|a, b| a.0 == b.0).count()
    }

    fn add(&mut self, piece: Piece<'a>, keep_id: bool, result: bool) {
        self.outputs.push(Output {
            piece,
            keep_id,
            result,
        });
    }

    fn place(&mut self, basis: &EditBasis, layout: Option<Layout>, source: &[Hit]) {
        self.result_range = layout.filter(|layout| layout.rectangular);
        let rectangle = self.result_range.into_iter().flat_map(|layout| {
            (layout.top..layout.top + layout.height).map(move |row| (row, layout.time))
        });
        let pieces = self
            .outputs
            .iter()
            .filter(|_| self.result_range.is_none())
            .map(|output| (output.piece.row, output.piece.time));
        self.replaced = basis.replacements(rectangle.chain(pieces), source, None);
    }

    fn retain_survivors(
        &mut self,
        basis: &EditBasis,
        session: &'a Session,
        source: &[Hit],
    ) -> Result<(), EditError> {
        let moving = self.action == ClipAction::Move;
        let mut source = source.iter().enumerate().peekable();
        let mut replaced = 0;
        while source.peek().is_some() || replaced < self.replaced.len() {
            let position = match (
                source.peek().map(|(_, hit)| hit.position),
                self.replaced.get(replaced).map(|(position, _)| *position),
            ) {
                (Some(left), Some(right)) => left.min(right),
                (Some(position), None) | (None, Some(position)) => position,
                (None, None) => unreachable!(),
            };
            let from = source.next_if(|(_, hit)| hit.position == position);
            let piece = basis.piece(session, position)?;
            self.originals.push(position);

            let first = replaced;
            while self
                .replaced
                .get(replaced)
                .is_some_and(|&(pos, _)| pos == position)
            {
                replaced += 1;
            }
            let masks = &self.replaced[first..replaced];
            let split = from.map_or(masks.len(), |(_, hit)| {
                masks.partition_point(|&(_, mask)| mask.start < hit.time.start)
            });
            // Destination cuts are disjoint from the (at most one) source cut.
            let cuts = masks[..split]
                .iter()
                .map(|&(_, span)| span)
                .chain(from.map(|(_, hit)| hit.time))
                .chain(masks[split..].iter().map(|&(_, span)| span));
            let mut start = piece.time.start;
            let mut retain_id = true;
            for (left, right) in cuts
                .map(|span| (span.start, span.end))
                .chain([(piece.time.end, piece.time.end)])
            {
                if start < left {
                    self.outputs.push(Output {
                        piece: piece.slice(Span { start, end: left })?,
                        keep_id: retain_id,
                        result: false,
                    });
                    retain_id = false;
                }
                start = right;
            }
            if moving
                && !retain_id
                && let Some((output, _)) = from
            {
                // Move placements are staged in source-hit order, before survivors.
                self.outputs[output].keep_id = false;
            }
        }
        Ok(())
    }

    fn validate(&mut self, basis: &EditBasis, sources: &EditSources<'_>) -> Result<(), EditError> {
        self.outputs.sort_unstable_by_key(|output| {
            (
                output.piece.row,
                output.piece.time.start,
                output.piece.sound.id,
            )
        });
        let mut previous: Option<Piece<'_>> = None;
        for output in &self.outputs {
            let piece = output.piece;
            if previous
                .is_some_and(|last| last.row == piece.row && last.time.end > piece.time.start)
            {
                return Err(EditError::Invalid);
            }
            piece.rate(sources)?;
            previous = Some(piece);
        }
        // Clips outside the delta stay put; none may intersect an output interval.
        let masks = self
            .outputs
            .iter()
            .map(|output| (output.piece.row, output.piece.time));
        let mut originals = self.originals.iter().copied().peekable();
        let mut conflict = false;
        basis.intersections(masks, |position, _| {
            while originals.next_if(|&original| original < position).is_some() {}
            conflict |= originals.peek() != Some(&position);
        });
        if conflict {
            return Err(EditError::Invalid);
        }
        Ok(())
    }

    fn preview(&self, basis: &EditBasis) -> ClipPreview {
        ClipPreview {
            destination_range: self
                .result_range
                .map(|layout| basis.range_selection(layout)),
            destinations: self
                .outputs
                .iter()
                .filter(|output| output.result)
                .map(|output| {
                    (
                        basis.rows[output.piece.row].track,
                        output.piece.time.range(),
                    )
                })
                .collect(),
            replaced: self
                .replaced
                .iter()
                .map(|(position, time)| (basis.rows[position.row].track, time.range()))
                .collect(),
            replacement_count: self.replacement_count(),
            changed: !self.is_empty(),
        }
    }

    fn into_delta(
        self,
        basis: &EditBasis,
        sources: &EditSources<'_>,
    ) -> Result<ClipDelta, EditError> {
        let session = sources.session;
        let replacement_count = self.replacement_count();
        let mut before = self
            .originals
            .into_iter()
            .map(|position| {
                let clip = &session.clips()[basis.entry(position).clip_index];
                let gain = session.value(clip.param()).ok_or(EditError::Invalid)?;
                Ok((Arc::clone(clip), gain))
            })
            .collect::<Result<Vec<_>, _>>()?;
        before.sort_unstable_by_key(|(clip, _)| clip.id());

        let mut after = Vec::with_capacity(self.outputs.len());
        let mut next_clip = session.next_clip;
        let mut names = None;
        let mut result = self.aligned_results;
        let mut new_end = Time::ZERO;
        for output in self.outputs {
            let Piece { sound, row, time } = output.piece;
            let (id, name) = if output.keep_id {
                (sound.id, Arc::clone(sound.name))
            } else {
                let id = ClipId::Audio(next_id(&mut next_clip)?);
                let names = names.get_or_insert_with(|| {
                    Names::new(session.clips().iter().map(|clip| clip.shared_name()))
                });
                (id, names.reserve(Arc::clone(sound.name)))
            };
            let rate_hz = sources
                .media(sound.media)
                .ok_or(EditError::Invalid)?
                .fingerprint()
                .rate_hz();
            after.push((
                Arc::new(Clip {
                    id,
                    channel: basis.rows[row].track,
                    name,
                    span: ClipSpan::Wav {
                        time: time.range(),
                        source_start: sound.source_start,
                        rate_hz,
                        take: sound.take,
                    },
                    material: Material::Wav(sound.media),
                    volume: Vec::new(),
                }),
                sound.gain,
            ));
            if output.result {
                result.push((row, time.start, id));
            }
            new_end = new_end.max(time.end);
        }
        after.sort_unstable_by_key(|(clip, _)| clip.id());
        result.sort_unstable();
        Ok(ClipDelta {
            action: self.action,
            after_end: remaining_end(session, &before, new_end),
            before_end: session.end_time(),
            before,
            after,
            next_clip,
            input_ids: self.input_ids,
            result_ids: result.into_iter().map(|(_, _, id)| id).collect(),
            input_range: self.input_range.map(|layout| basis.range_selection(layout)),
            result_range: self
                .result_range
                .map(|layout| basis.range_selection(layout)),
            replacement_count,
        })
    }
}

fn remaining_end(session: &Session, before: &[(Arc<Clip>, f32)], new_end: Time) -> Time {
    let old_end = session.end_time();
    if new_end >= old_end {
        return new_end;
    }
    if !before
        .iter()
        .any(|(clip, _)| clip.time_range().is_some_and(|time| time.end == old_end))
    {
        return old_end;
    }
    let mut before = before.iter().peekable();
    session
        .clips()
        .iter()
        .filter_map(|clip| {
            if before.next_if(|(old, _)| old.id() == clip.id()).is_some() {
                None
            } else {
                clip.time_range().map(|time| time.end)
            }
        })
        .fold(new_end, Time::max)
}

impl Layout {
    fn at(self, top: usize, start: Time) -> Result<Self, EditError> {
        Ok(Self {
            top,
            time: Span::starting(start, self.time.len())?,
            ..self
        })
    }
}

impl EditBasis {
    pub fn preview(&self, session: &Session, edit: &ClipEdit) -> Result<ClipPreview, EditError> {
        Ok(self.calculate(session, edit)?.preview(self))
    }

    fn range_selection(&self, layout: Layout) -> Selection {
        Selection::Range {
            tracks: self.rows[layout.top..layout.top + layout.height]
                .iter()
                .map(|row| row.track)
                .collect(),
            time: layout.time.range(),
        }
    }

    // Masks are ordered and disjoint per row; the cursor never revisits a clip
    // except when that clip spans more than one mask. Skip gaps by binary search.
    fn intersections(
        &self,
        masks: impl IntoIterator<Item = (usize, Span)>,
        mut hit: impl FnMut(Position, Span),
    ) {
        let mut last_row = None;
        let mut column = 0;
        for (row, mask) in masks {
            let clips = &self.rows[row].clips;
            if last_row != Some(row) {
                last_row = Some(row);
                column = 0;
            }
            if clips
                .get(column)
                .is_some_and(|clip| clip.time.end <= mask.start)
            {
                column += clips[column..].partition_point(|clip| clip.time.end <= mask.start);
            }
            while let Some(clip) = clips.get(column) {
                let Some(time) = clip.time.intersection(mask) else {
                    break;
                };
                hit(Position { row, column }, time);
                if clip.time.end > mask.end {
                    break;
                }
                column += 1;
            }
        }
    }

    fn replacements(
        &self,
        masks: impl IntoIterator<Item = (usize, Span)>,
        source: &[Hit],
        ignore: Option<Position>,
    ) -> Vec<(Position, Span)> {
        let mut source = source.iter().peekable();
        let mut replaced: Vec<(Position, Span)> = Vec::new();
        self.intersections(masks, |position, time| {
            if Some(position) == ignore {
                return;
            }
            while source.next_if(|hit| hit.position < position).is_some() {}
            let mut add = |start, end| {
                if start >= end {
                    return;
                }
                if let Some((last, span)) = replaced.last_mut()
                    && *last == position
                    && span.end == start
                {
                    span.end = end;
                } else {
                    replaced.push((position, Span { start, end }));
                }
            };
            if let Some(hit) = source.peek().filter(|hit| hit.position == position) {
                add(time.start, time.end.min(hit.time.start));
                add(time.start.max(hit.time.end), time.end);
            } else {
                add(time.start, time.end);
            }
        });
        replaced
    }

    fn transfer<'a>(
        &self,
        session: &'a Session,
        action: ClipAction,
        picking: Picking,
        to: Layout,
    ) -> Result<Plan<'a>, EditError> {
        let mut plan = Plan::new(action);
        let Picking { layout, hits } = picking;
        if action == ClipAction::Move && layout.top == to.top && layout.time.start == to.time.start
        {
            return Ok(plan);
        }
        plan.input_range = layout.rectangular.then_some(layout);
        let moving = action == ClipAction::Move;
        let tick_delta = difference(to.time.start, layout.time.start);
        for hit in &hits {
            let mut piece = self.piece(session, hit.position)?.slice(hit.time)?;
            plan.input_ids.push(piece.sound.id);
            piece.row = to.top + (piece.row - layout.top);
            piece.time = Span {
                start: offset(piece.time.start, tick_delta)?,
                end: offset(piece.time.end, tick_delta)?,
            };
            plan.add(piece, moving, true);
        }
        let source = if moving { &hits[..] } else { &[] };
        plan.place(self, Some(to), source);
        plan.retain_survivors(self, session, source)?;
        Ok(plan)
    }

    fn calculate<'a>(
        &self,
        session: &'a Session,
        edit: &'a ClipEdit,
    ) -> Result<Plan<'a>, EditError> {
        if session.is_demo() {
            return Err(EditError::Unavailable);
        }
        if self.origin != session.origin()
            || self.revision != session.revision()
            || edit.origin != self.origin
            || edit.base_revision != self.revision
        {
            return Err(EditError::StaleClipEdit);
        }

        let mut plan = match edit.operation() {
            Operation::Move {
                selection,
                at,
                track,
            } => {
                let picking = self.pick(selection)?.with_audio()?;
                let row = self.track(*track, picking.layout.height)?;
                let to = picking.layout.at(row, *at)?;
                self.transfer(session, ClipAction::Move, picking, to)?
            }
            Operation::Duplicate(selection) => {
                let picking = self.pick(selection)?.with_audio()?;
                let to = picking
                    .layout
                    .at(picking.layout.top, picking.layout.time.end)?;
                self.transfer(session, ClipAction::Duplicate, picking, to)?
            }
            Operation::Paste { content, at, track } => {
                if !content.available_in(session) {
                    return Err(EditError::ClipboardUnavailable);
                }
                let layout = Layout {
                    top: self.track(*track, content.height)?,
                    height: content.height,
                    time: Span::starting(*at, content.width)?,
                    rectangular: content.rectangular,
                };
                let mut plan = Plan::new(ClipAction::Paste);
                for copied in &content.pieces {
                    let start = offset(*at, i128::from(copied.offset))?;
                    plan.add(
                        Piece {
                            sound: copied.sound.with_name(&copied.sound.name),
                            row: layout.top + copied.row,
                            time: Span::starting(start, copied.length)?,
                        },
                        false,
                        true,
                    );
                }
                plan.place(self, Some(layout), &[]);
                plan.retain_survivors(self, session, &[])?;
                plan
            }
            Operation::Delete(selection) => {
                let Picking { layout, hits } = self.pick(selection)?.with_audio()?;
                let mut plan = Plan::new(ClipAction::Delete);
                plan.input_range = layout.rectangular.then_some(layout);
                for hit in &hits {
                    let entry = self.entry(hit.position);
                    plan.input_ids.push(session.clips()[entry.clip_index].id());
                }
                plan.retain_survivors(self, session, &hits)?;
                plan
            }
            Operation::Trim { clip, edge, at } => {
                let mut plan = Plan::new(ClipAction::Trim);
                let position = self.position(*clip)?;
                let piece = self.piece(session, position)?;
                let old = piece.time;
                let time = match edge {
                    Edge::Start => Span::new(*at, old.end)?,
                    Edge::End => Span::new(old.start, *at)?,
                };
                if time != old {
                    plan.input_ids.push(*clip);
                    plan.add(piece.slice(time)?, true, true);
                    let extension = match edge {
                        Edge::Start if time.start < old.start => Some(Span {
                            start: time.start,
                            end: old.start,
                        }),
                        Edge::End if time.end > old.end => Some(Span {
                            start: old.end,
                            end: time.end,
                        }),
                        _ => None,
                    };
                    plan.replaced = self.replacements(
                        extension.into_iter().map(|span| (piece.row, span)),
                        &[],
                        Some(position),
                    );
                    plan.retain_survivors(self, session, &[])?;
                    let index = plan.originals.partition_point(|&old| old < position);
                    plan.originals.insert(index, position);
                }
                plan
            }
            Operation::Split { clips, at } => {
                let Picking { hits, .. } = self.pick_clips(clips)?;
                let mut plan = Plan::new(ClipAction::Split);
                for hit in hits {
                    if hit.time.start < *at && *at < hit.time.end {
                        let piece = self.piece(session, hit.position)?;
                        plan.originals.push(hit.position);
                        plan.input_ids.push(piece.sound.id);
                        plan.add(
                            piece.slice(Span {
                                start: hit.time.start,
                                end: *at,
                            })?,
                            true,
                            false,
                        );
                        plan.add(
                            piece.slice(Span {
                                start: *at,
                                end: hit.time.end,
                            })?,
                            false,
                            true,
                        );
                    }
                }
                plan
            }
            Operation::SplitRange { tracks, time } => {
                let Picking { layout, hits } = self.pick_range(tracks, time)?;
                let mut plan = Plan::new(ClipAction::SplitRange);
                plan.input_range = Some(layout);
                for hit in hits {
                    let piece = self.piece(session, hit.position)?;
                    let old = piece.time;
                    plan.input_ids.push(piece.sound.id);
                    if hit.time == old {
                        plan.aligned_results
                            .push((piece.row, old.start, piece.sound.id));
                        continue;
                    }
                    plan.originals.push(hit.position);
                    let left = old.start < hit.time.start;
                    if left {
                        plan.add(
                            piece.slice(Span {
                                start: old.start,
                                end: hit.time.start,
                            })?,
                            true,
                            false,
                        );
                    }
                    plan.add(piece.slice(hit.time)?, !left, true);
                    if hit.time.end < old.end {
                        plan.add(
                            piece.slice(Span {
                                start: hit.time.end,
                                end: old.end,
                            })?,
                            false,
                            false,
                        );
                    }
                }
                plan
            }
        };
        plan.validate(self, &EditSources::existing(session))?;
        Ok(plan)
    }
}

impl Session {
    pub fn preview_clips(&self, edit: &ClipEdit) -> Result<ClipPreview, EditError> {
        self.edit_basis().preview(self, edit)
    }

    pub(super) fn prepare_clip_edit(&self, edit: ClipEdit) -> Result<Option<ClipDelta>, EditError> {
        let basis = self.edit_basis();
        let plan = basis.calculate(self, &edit)?;
        if plan.is_empty() {
            return Ok(None);
        }
        plan.into_delta(&basis, &EditSources::existing(self))
            .map(Some)
    }

    pub(super) fn prepare_take_clips<'a>(
        &'a self,
        action: ClipAction,
        targets: impl IntoIterator<Item = (&'a Take, &'a Range<Time>)>,
        added_media: &[MediaSource],
        added_takes: &[Take],
        next_take: &mut u64,
    ) -> Result<Option<(ClipDelta, Vec<Take>)>, EditError> {
        let basis = self.edit_basis();
        let mut plan = Plan::new(action);
        for (take, range) in targets {
            let row = basis.track(take.track(), 1)?;
            let time = Span::new(range.start, range.end)?;
            let channel = self.channel(take.track()).ok_or(EditError::Invalid)?;
            let piece = Piece {
                sound: Sound {
                    id: ClipId::Audio(self.next_clip),
                    name: &channel.name,
                    media: take.media(),
                    take: Some(take.id()),
                    gain: take.gain_db(),
                    source_start: take
                        .source_start_at(time.start)
                        .ok_or(EditError::ClipBounds)?,
                },
                row,
                time,
            };
            let mut start = time.start;
            if action == ClipAction::Comp {
                // Keep already matching pieces (and their IDs) even when the swipe also
                // covers gaps or different takes.
                let clips = &basis.rows[row].clips;
                for entry in &clips[clips.partition_point(|clip| clip.time.end <= time.start)..] {
                    let Some(overlap) = time.intersection(entry.time) else {
                        break;
                    };
                    let clip = &self.clips[entry.clip_index];
                    if self.value(clip.param()) != Some(take.gain_db())
                        || take.active_range(clip).as_ref() != Some(&entry.time.range())
                    {
                        continue;
                    }
                    if start < overlap.start {
                        plan.add(
                            piece.slice(Span {
                                start,
                                end: overlap.start,
                            })?,
                            false,
                            true,
                        );
                    }
                    start = overlap.end;
                }
            }
            if start < time.end {
                plan.add(
                    piece.slice(Span {
                        start,
                        end: time.end,
                    })?,
                    false,
                    true,
                );
            }
        }
        if plan.is_empty() {
            return Ok(None);
        }
        plan.outputs
            .sort_unstable_by_key(|out| (out.piece.row, out.piece.time.start));
        plan.place(&basis, None, &[]);
        let mut originals = Vec::new();
        for &(position, time) in &plan.replaced {
            let clip = &self.clips[basis.entry(position).clip_index];
            let piece = basis.piece(self, position)?.slice(time)?;
            let active = clip
                .take_id()
                .and_then(|id| self.take(id))
                .filter(|take| take.gain_db() == piece.sound.gain)
                .and_then(|take| take.active_range(clip));
            if active.is_some_and(|active| active.start <= time.start && active.end >= time.end) {
                continue;
            }
            originals.push(Take {
                id: TakeId(next_id(next_take)?),
                track: clip.channel(),
                media: piece.sound.media,
                time: time.range(),
                source_start: piece.sound.source_start,
                gain_db: piece.sound.gain,
                kind: TakeKind::Original,
            });
        }
        plan.retain_survivors(&basis, self, &[])?;
        plan.input_ids.extend(
            plan.originals
                .iter()
                .map(|&position| self.clips[basis.entry(position).clip_index].id()),
        );
        let sources = EditSources {
            session: self,
            added_media,
            added_takes,
        };
        plan.validate(&basis, &sources)?;
        Ok(Some((plan.into_delta(&basis, &sources)?, originals)))
    }

    pub(super) fn write_clips(&mut self, delta: &ClipDelta, forward: bool) {
        let (removed, added, end) = if forward {
            (&delta.before, &delta.after, delta.after_end)
        } else {
            (&delta.after, &delta.before, delta.before_end)
        };
        let mut merged = Vec::with_capacity(self.clips.len() - removed.len() + added.len());
        let mut removed = removed.iter().peekable();
        let mut added = added.iter().peekable();
        for clip in std::mem::take(&mut self.clips) {
            while let Some((added, gain)) = added.next_if(|(item, _)| item.id() <= clip.id()) {
                self.mix.values.insert(added.param(), *gain);
                merged.push(Arc::clone(added));
            }
            if removed
                .next_if(|(item, _)| item.id() == clip.id())
                .is_none()
            {
                merged.push(clip);
            } else if merged.last().is_none_or(|item| item.id() != clip.id()) {
                self.mix.values.remove(&clip.param());
            }
        }
        merged.extend(added.map(|(clip, gain)| {
            self.mix.values.insert(clip.param(), *gain);
            Arc::clone(clip)
        }));
        self.clips = merged;
        self.end_time = end;
        self.next_clip = self.next_clip.max(delta.next_clip);
    }
}

#[cfg(test)]
mod tests;
