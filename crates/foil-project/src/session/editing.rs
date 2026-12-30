use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use super::{
    Channel, ChannelId, Clip, ClipId, ClipSpan, EditError, Material, MediaId, MediaSource, Param,
    Session, Take, TakeId, TakeKind, check_layers,
    import::{Names, next_id},
    midi::{self, MidiPhrase},
    timing::{
        AudioAnchor, AudioPlacement, AudioTempo, AudioWarp, FileTiming, PinnedWarp, warp_error,
    },
};
use crate::time::{TempoMap, Time, TimeError};

mod fades;
use super::Crossfade;
use fades::{FadeChanges, FadeIntent, FadePlacement};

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
    SetFades {
        clip: ClipId,
        fade_in: Time,
        fade_out: Time,
    },
    SetCrossfade {
        left: ClipId,
        right: ClipId,
        duration: Time,
    },
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ClipEdit {
    origin: u64,
    base_revision: u64,
    operation: Operation,
    layers: bool,
}

impl ClipEdit {
    pub fn new(session: &Session, operation: Operation) -> Self {
        Self {
            origin: session.origin(),
            base_revision: session.revision(),
            operation,
            layers: false,
        }
    }

    /// Stacks placed audio above what is already there instead of replacing it.
    /// Instrument parts never overlap, so this leaves them unchanged.
    pub fn with_layers(mut self, enabled: bool) -> Self {
        self.layers = enabled;
        self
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

/// An immutable snapshot of selected material, independent of later clip changes.
#[derive(Debug)]
#[non_exhaustive]
pub struct ClipClipboard {
    origin: u64,
    // The copied rectangle in ticks and quarter notes, and the tempo both were measured in.
    width: u64,
    quarters: f64,
    tempo: TempoMap,
    height: usize,
    rectangular: bool,
    midi_width: Option<u64>,
    instrument_rows: Vec<bool>,
    pieces: Vec<CopiedPiece>,
    crossfades: Vec<Crossfade>,
}

impl ClipClipboard {
    pub fn can_paste(&self, session: &Session, track: ChannelId) -> bool {
        if !self.available_in(session) {
            return false;
        }
        let channels = session.channels();
        let Some(start) = channels.iter().position(|channel| channel.id() == track) else {
            return false;
        };
        let Some(destination) = channels.get(start..start.saturating_add(self.height)) else {
            return false;
        };
        destination.iter().all(|channel| channel.id().is_source())
            && self.matches_rows(|row| destination[row].is_instrument())
    }

    /// Rewrites how each copied WAV maps to the song before it is pasted, given its placement
    /// and the warp it had where it was copied. Returned ticks put the piece that far after the
    /// paste position on every track; `None` leaves its spacing to the track mode.
    pub(super) fn repin_audio(
        &mut self,
        mut repin: impl FnMut(
            MediaId,
            &AudioPlacement,
            &AudioWarp,
        ) -> Result<(AudioPlacement, Option<u64>), EditError>,
    ) -> Result<(), EditError> {
        for piece in &mut self.pieces {
            if let SoundKind::Wav {
                media,
                placement,
                warp,
                ..
            } = &mut piece.sound.kind
            {
                let (next, ticks) = repin(*media, placement, warp)?;
                *placement = next;
                if let Some(ticks) = ticks {
                    piece.offset = ticks;
                    piece.quarters = None;
                }
            }
        }
        Ok(())
    }

    /// Lets a copy from another version of the same project be pasted into `session`, into a
    /// range the caller has already cleared. Only the pieces replace anything: the rectangle was
    /// measured in the other song and can reach past that range.
    /// The caller supplies the media and takes named by [`Self::recordings`].
    pub(super) fn adopt(&mut self, session: &Session) {
        self.origin = session.origin();
        self.rectangular = false;
    }

    pub(super) fn recordings(&self) -> impl Iterator<Item = (MediaId, Option<TakeId>)> + '_ {
        self.pieces
            .iter()
            .filter_map(|piece| match piece.sound.kind {
                SoundKind::Wav { media, take, .. } => Some((media, take)),
                SoundKind::Midi { .. } => None,
            })
    }

    /// Plays the same audio without its link to a take that cannot come along.
    pub(super) fn detach_take(&mut self, id: TakeId) {
        for piece in &mut self.pieces {
            if let SoundKind::Wav { take, .. } = &mut piece.sound.kind
                && *take == Some(id)
            {
                *take = None;
            }
        }
    }

    fn matches_rows(&self, is_instrument: impl Fn(usize) -> bool) -> bool {
        if self.rectangular {
            self.instrument_rows
                .iter()
                .enumerate()
                .all(|(row, &kind)| kind == is_instrument(row))
        } else {
            self.pieces
                .iter()
                .all(|piece| piece.sound.kind.is_midi() == is_instrument(piece.row))
        }
    }

    fn available_in(&self, session: &Session) -> bool {
        self.origin == session.origin()
            && self.pieces.iter().all(|piece| match piece.sound.kind {
                SoundKind::Wav { media, take, .. } => {
                    session.media(media).is_some()
                        && take.is_none_or(|id| session.take(id).is_some())
                }
                SoundKind::Midi { .. } => true,
            })
    }
}

#[derive(Debug)]
struct CopiedPiece {
    sound: Sound<Arc<str>, Arc<MidiPhrase>>,
    row: usize,
    // Pulses on instrument rows; ticks on audio rows.
    offset: u64,
    length: u64,
    /// Quarter notes from the selection start, which audio that follows the tempo keeps.
    /// Without them the tick offset applies on every track.
    quarters: Option<f64>,
}

#[derive(Debug, Clone)]
struct Sound<N, P> {
    id: ClipId,
    name: N,
    kind: SoundKind<P>,
}

#[derive(Debug, Clone)]
enum SoundKind<P> {
    Wav {
        media: MediaId,
        take: Option<TakeId>,
        gain: f32,
        placement: AudioPlacement,
        warp: AudioWarp,
        fades: [u64; 2],
        layer: u64,
    },
    Midi {
        phrase: P,
        source_start: i128,
        original_length: u64,
        velocity: f32,
        muted: bool,
    },
}

impl<P> SoundKind<P> {
    fn is_midi(&self) -> bool {
        matches!(self, Self::Midi { .. })
    }

    fn map_phrase<Q>(self, map: impl FnOnce(P) -> Q) -> SoundKind<Q> {
        match self {
            Self::Wav {
                media,
                take,
                gain,
                placement,
                warp,
                fades,
                layer,
            } => SoundKind::Wav {
                media,
                take,
                gain,
                placement,
                warp,
                fades,
                layer,
            },
            Self::Midi {
                phrase,
                source_start,
                original_length,
                velocity,
                muted,
            } => SoundKind::Midi {
                phrase: map(phrase),
                source_start,
                original_length,
                velocity,
                muted,
            },
        }
    }
}

impl Sound<Arc<str>, Arc<MidiPhrase>> {
    fn borrowed(&self) -> Sound<&Arc<str>, &Arc<MidiPhrase>> {
        let Self { id, name, kind } = self;
        let kind = match kind {
            SoundKind::Wav {
                media,
                take,
                gain,
                placement,
                warp,
                fades,
                layer,
            } => SoundKind::Wav {
                media: *media,
                take: *take,
                gain: *gain,
                placement: placement.clone(),
                warp: warp.clone(),
                fades: *fades,
                layer: *layer,
            },
            SoundKind::Midi {
                phrase,
                source_start,
                original_length,
                velocity,
                muted,
            } => SoundKind::Midi {
                phrase,
                source_start: *source_start,
                original_length: *original_length,
                velocity: *velocity,
                muted: *muted,
            },
        };
        Sound {
            id: *id,
            name,
            kind,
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

fn pulse(tempo: &TempoMap, time: Time) -> Result<u64, EditError> {
    tempo.pulse_at(time).map_err(|_| EditError::ClipBounds)
}

fn pulse_time(tempo: &TempoMap, pulse: u64) -> Result<Time, EditError> {
    tempo
        .time_at_pulse(pulse)
        .map_err(|_| EditError::ClipBounds)
}

fn pulse_span(tempo: &TempoMap, start: u64, end: u64) -> Result<Span, EditError> {
    Span::new(pulse_time(tempo, start)?, pulse_time(tempo, end)?)
}

fn shift_pulse(pulse: u64, delta: i128) -> Result<u64, EditError> {
    u64::try_from(i128::from(pulse) + delta).map_err(|_| EditError::ClipBounds)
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

/// The same mapping rooted at `source.start`, a position that `warp` places in the song.
fn rebase(
    placement: &AudioPlacement,
    warp: &AudioWarp,
    source: Range<Time>,
    map: &TempoMap,
) -> Result<AudioPlacement, TimeError> {
    let anchor = if source.start == placement.source().start {
        placement.anchor().clone()
    } else {
        match placement.anchor() {
            AudioAnchor::Time(_) => AudioAnchor::Time(warp.song_at(source.start)?),
            AudioAnchor::Quarter(_) => warp.anchor_at(source.start, map)?,
            AudioAnchor::Pinned { warp: pinned, .. } => {
                let at = warp.song_at(source.start)?;
                // A crossfade can hold the clip away from its anchor, so measure what is heard.
                let was = warp.song_at(placement.source().start)?;
                // The pinned song ran at this placement's speed relative to the new one.
                let moved = difference(at, was) * i128::from(placement.speed_ppm()) / 1_000_000;
                let original = u64::try_from(i128::from(pinned.original_start().ticks()) + moved)
                    .map_err(|_| TimeError::Overflow)?;
                AudioAnchor::Pinned {
                    start: at,
                    warp: Arc::new(PinnedWarp::new(
                        pinned.map().clone(),
                        Time::from_ticks(original),
                        pinned.file().cloned(),
                        pinned.speed_ppm(),
                    )?),
                }
            }
        }
    };
    AudioPlacement::new(
        source,
        anchor,
        placement.take_timing().cloned(),
        placement.speed_ppm(),
    )
}

/// A clip outside a transition stays where it sounds: an anchor that no longer says so moves
/// to its actual `start`.
fn settled(
    placement: &AudioPlacement,
    start: Time,
    mode: AudioTempo,
    file: Option<&FileTiming>,
    map: &TempoMap,
) -> Result<Option<(AudioPlacement, AudioWarp)>, TimeError> {
    let own = AudioWarp::new(placement, mode, file, map)
        .and_then(|warp| warp.song_at(placement.source().start));
    if own.is_ok_and(|at| at.ticks().abs_diff(start.ticks()) <= 1) {
        return Ok(None);
    }
    let placement = placement.reanchor(start, mode, map)?;
    let warp = AudioWarp::new(&placement, mode, file, map)?;
    Ok(Some((placement, warp)))
}

/// Where audio `ticks` and `quarters` after a selection start lands when that start moves to `at`.
/// Both were measured in the `measured` tempo.
fn spaced_start(
    map: &TempoMap,
    mode: AudioTempo,
    at: Time,
    ticks: i128,
    quarters: f64,
    measured: &TempoMap,
) -> Result<Time, EditError> {
    // Under one unchanged constant tempo the ticks already keep the beats, without rounding.
    if mode == AudioTempo::Fixed
        || ticks == 0
        || (map.is_constant() && map.points() == measured.points())
    {
        offset(at, ticks)
    } else {
        map.time_at(map.beat_at(at) + quarters)
            .map_err(|_| EditError::ClipBounds)
    }
}

#[derive(Clone)]
struct Piece<'a> {
    sound: Sound<&'a Arc<str>, &'a Arc<MidiPhrase>>,
    row: usize,
    time: Span,
}

impl Piece<'_> {
    /// Audio keeps its warp, so both sides of a cut read on from the same source position.
    /// Its new edges are where that warp plays the source positions nearest `time`.
    fn slice(&self, time: Span, tempo: &TempoMap) -> Result<Self, EditError> {
        let mut piece = self.clone();
        piece.time = time;
        match &mut piece.sound.kind {
            SoundKind::Wav {
                placement,
                warp,
                fades,
                ..
            } => {
                let failed = |error| warp_error(self.sound.id, error);
                let old = placement.source();
                let mut source = old.clone();
                // Rounding must not carry a cut inside the clip past its source edges.
                if time.start != self.time.start {
                    source.start = warp.source_at(time.start).map_err(failed)?;
                    if time.start > self.time.start {
                        source.start = source.start.max(old.start);
                    }
                }
                if time.end != self.time.end {
                    source.end = warp.source_at(time.end).map_err(failed)?;
                    if time.end < self.time.end {
                        source.end = source.end.min(old.end);
                    }
                }
                if source != old {
                    let start = if source.start == old.start {
                        self.time.start
                    } else {
                        warp.song_at(source.start).map_err(failed)?
                    };
                    let end = if source.end == old.end {
                        self.time.end
                    } else {
                        warp.song_at(source.end).map_err(failed)?
                    };
                    *placement = rebase(placement, warp, source, tempo).map_err(failed)?;
                    piece.time = Span::new(start, end)?;
                } else {
                    piece.time = self.time;
                }
                fades[0] = if time.start == self.time.start {
                    fades[0].min(piece.time.len())
                } else {
                    0
                };
                fades[1] = if time.end == self.time.end {
                    fades[1].min(piece.time.len() - fades[0])
                } else {
                    0
                };
            }
            SoundKind::Midi { source_start, .. } => {
                *source_start += i128::from(pulse(tempo, time.start)?)
                    - i128::from(pulse(tempo, self.time.start)?);
            }
        }
        Ok(piece)
    }

    /// Whether `time` reaches at least one source tick. A stretch can leave less than that.
    fn has_audio(&self, time: Span) -> bool {
        match &self.sound.kind {
            SoundKind::Wav { warp, .. } => !matches!(
                (warp.source_at(time.start), warp.source_at(time.end)),
                (Ok(start), Ok(end)) if start >= end
            ),
            SoundKind::Midi { .. } => true,
        }
    }

    /// Re-bases audio at `start` as a track in `mode` places it. A pinned passage keeps its
    /// mapping and only moves.
    fn relocate(
        &mut self,
        start: Time,
        mode: AudioTempo,
        sources: &EditSources<'_>,
        map: &TempoMap,
    ) -> Result<(), EditError> {
        let id = self.sound.id;
        let failed = |error| warp_error(id, error);
        let SoundKind::Wav {
            media,
            placement,
            warp,
            fades,
            ..
        } = &mut self.sound.kind
        else {
            return Err(EditError::TrackBounds);
        };
        *placement = placement.reanchor(start, mode, map).map_err(failed)?;
        let file = sources
            .media(*media)
            .ok_or(EditError::Invalid)?
            .file_timing();
        *warp = AudioWarp::new(placement, mode, file, map).map_err(failed)?;
        let heard = warp.song_range(placement.source()).map_err(failed)?;
        self.time = Span::new(heard.start, heard.end)?;
        fades[0] = fades[0].min(self.time.len());
        fades[1] = fades[1].min(self.time.len() - fades[0]);
        Ok(())
    }

    fn validate(&self, sources: &EditSources<'_>) -> Result<(), EditError> {
        let SoundKind::Wav {
            media,
            take,
            gain,
            placement,
            warp,
            fades: [fade_in, fade_out],
            ..
        } = &self.sound.kind
        else {
            let tempo = sources.session.tempo();
            return (pulse(tempo, self.time.start)? < pulse(tempo, self.time.end)?)
                .then_some(())
                .ok_or(EditError::ClipBounds);
        };
        if *fade_in > self.time.len() || *fade_out > self.time.len() - fade_in {
            return Err(EditError::FadeBounds);
        }
        let source_media = sources.media(*media).ok_or(EditError::Invalid)?;
        let source = source_media.fingerprint();
        let rate = source.rate_hz();
        let duration =
            Time::from_frames(source.total_frames(), rate).map_err(|_| EditError::Invalid)?;
        let range = placement.source();
        if range.end > duration {
            return Err(EditError::ClipBounds);
        }
        if let Some(id) = *take {
            let take = sources.take(id).ok_or(EditError::Invalid)?;
            if take.media() != *media {
                return Err(EditError::Invalid);
            }
            let span = take.source_time_range();
            if range.start < span.start || range.end > span.end {
                return Err(EditError::ClipBounds);
            }
        }
        warp.validate_range(range)
            .map_err(|error| warp_error(self.sound.id, error))?;
        let (min, max) = Param::ClipGain(self.sound.id).bounds();
        if !(min..=max).contains(gain) {
            return Err(EditError::Invalid);
        }
        Ok(())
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
    layer: u64,
    /// The latest end among this and all earlier entries of the row.
    reach: Time,
}

#[derive(Debug)]
struct Row {
    track: ChannelId,
    instrument: bool,
    mode: AudioTempo,
    clips: Vec<Entry>,
}

/// A revision-bound index of the source tracks and their clip intervals.
#[derive(Debug)]
#[non_exhaustive]
pub struct EditBasis {
    origin: u64,
    revision: u64,
    tempo: TempoMap,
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
                instrument: channel.is_instrument(),
                mode: channel.tempo_mode(),
                clips: Vec::new(),
            });
        }
        for (clip_index, clip) in self.clips().iter().enumerate() {
            if let (Some(row), Some(time)) = (tracks.get(&clip.channel()), clip.time_range()) {
                rows[*row].clips.push(Entry {
                    clip_index,
                    time: Span {
                        start: time.start,
                        end: time.end,
                    },
                    layer: clip.layer(),
                    reach: time.end,
                });
            }
        }
        let mut ids = HashMap::with_capacity(self.clips().len());
        for (row, entries) in rows.iter_mut().enumerate() {
            // Storage index breaks ties in clip ID order.
            entries
                .clips
                .sort_unstable_by_key(|entry| (entry.time.start, entry.layer, entry.clip_index));
            let mut reach = Time::ZERO;
            for (column, entry) in entries.clips.iter_mut().enumerate() {
                reach = reach.max(entry.time.end);
                entry.reach = reach;
                ids.insert(
                    self.clips()[entry.clip_index].id(),
                    Position { row, column },
                );
            }
        }
        EditBasis {
            origin: self.origin(),
            revision: self.revision(),
            tempo: self.tempo.clone(),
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
        let Picking { layout, hits } = basis.pick(selection)?.nonempty()?;
        let mut pieces = Vec::with_capacity(hits.len());
        let sources = EditSources::existing(self);
        for hit in hits {
            let piece = basis
                .piece(self, hit.position)?
                .slice(hit.time, &basis.tempo)?;
            piece.validate(&sources)?;
            let (offset, length) = if piece.sound.kind.is_midi() {
                let start = pulse(&basis.tempo, piece.time.start)?;
                (
                    start - pulse(&basis.tempo, layout.time.start)?,
                    pulse(&basis.tempo, piece.time.end)? - start,
                )
            } else {
                (
                    hit.time.start.ticks() - layout.time.start.ticks(),
                    piece.time.len(),
                )
            };
            let quarters =
                Some(basis.tempo.beat_at(hit.time.start) - basis.tempo.beat_at(layout.time.start));
            pieces.push(CopiedPiece {
                sound: Sound {
                    id: piece.sound.id,
                    name: Arc::clone(piece.sound.name),
                    kind: piece.sound.kind.map_phrase(Arc::clone),
                },
                row: piece.row - layout.top,
                offset,
                length,
                quarters,
            });
        }
        let instrument_rows: Vec<_> = basis.rows[layout.top..layout.top + layout.height]
            .iter()
            .map(|row| row.instrument)
            .collect();
        let midi_width = if layout.rectangular && instrument_rows.contains(&true) {
            Some(pulse(&basis.tempo, layout.time.end)? - pulse(&basis.tempo, layout.time.start)?)
        } else {
            None
        };
        Ok(ClipClipboard {
            origin: self.origin(),
            width: layout.time.len(),
            quarters: basis.tempo.beat_at(layout.time.end) - basis.tempo.beat_at(layout.time.start),
            tempo: basis.tempo.clone(),
            height: layout.height,
            rectangular: layout.rectangular,
            midi_width,
            instrument_rows,
            crossfades: fades::copy_crossfades(self, &pieces),
            pieces,
        })
    }
}

impl Picking {
    fn nonempty(self) -> Result<Self, EditError> {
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
        let value = session.value(clip.param()).ok_or(EditError::Invalid)?;
        let kind = match (&clip.material, &clip.span) {
            (
                Material::Wav(media),
                ClipSpan::Wav {
                    placement,
                    warp,
                    take,
                    fade_in_ticks,
                    fade_out_ticks,
                    ..
                },
            ) => SoundKind::Wav {
                media: *media,
                take: *take,
                gain: value,
                placement: placement.clone(),
                warp: warp.clone(),
                fades: [*fade_in_ticks, *fade_out_ticks],
                layer: entry.layer,
            },
            (Material::Midi(phrase), ClipSpan::Midi { length_pulses, .. }) => SoundKind::Midi {
                phrase,
                source_start: 0,
                original_length: *length_pulses,
                velocity: value,
                muted: clip.muted,
            },
            _ => return Err(EditError::Invalid),
        };
        Ok(Piece {
            sound: Sound {
                id: clip.id(),
                name: &clip.name,
                kind,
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
        let mut time = Span::new(time.start, time.end)?;
        let mut hits = Vec::new();
        let rows = top..top + tracks.len();
        let midi_time = if self.rows[rows.clone()].iter().any(|row| row.instrument) {
            self.snap_span(time)?
        } else {
            time
        };
        if self.rows[rows.clone()].iter().all(|row| row.instrument) {
            time = midi_time;
        }
        self.intersections(
            rows.map(|row| {
                (
                    row,
                    if self.rows[row].instrument {
                        midi_time
                    } else {
                        time
                    },
                )
            }),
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

    fn snap_span(&self, span: Span) -> Result<Span, EditError> {
        pulse_span(
            &self.tempo,
            pulse(&self.tempo, span.start)?,
            pulse(&self.tempo, span.end)?,
        )
    }

    fn snap_at(&self, row: usize, time: Time) -> Result<Time, EditError> {
        if self.rows[row].instrument {
            pulse_time(&self.tempo, pulse(&self.tempo, time)?)
        } else {
            Ok(time)
        }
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
    fade_changes: Vec<ClipId>,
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

    /// Clips whose existing fade will be removed or shortened.
    pub fn fade_changes(&self) -> &[ClipId] {
        &self.fade_changes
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
    Fade,
    Crossfade,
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
    next_event: u64,
    input_ids: Vec<ClipId>,
    result_ids: Vec<ClipId>,
    input_range: Option<Selection>,
    result_range: Option<Selection>,
    replacement_count: usize,
    fades: FadeChanges,
}

impl ClipDelta {
    pub(super) const fn next_clip_id(&self) -> u64 {
        self.next_clip
    }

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

    pub const fn hard_cut_count(&self) -> usize {
        self.fades.hard_cuts
    }

    pub fn fade_changes(&self) -> &[ClipId] {
        &self.fades.affected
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
    fade_intent: FadeIntent<'a>,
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
            fade_intent: FadeIntent::None,
        }
    }

    fn is_empty(&self) -> bool {
        self.originals.is_empty()
            && self.outputs.is_empty()
            && !matches!(self.fade_intent, FadeIntent::Set { .. })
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

    /// `copied` holds the tempo the rectangle was measured in and its width in quarter notes.
    fn place(
        &mut self,
        basis: &EditBasis,
        layout: Option<Layout>,
        copied: (&TempoMap, f64),
        midi_time: Option<Span>,
        source: &[Hit],
        layers: bool,
    ) -> Result<(), EditError> {
        // Layered audio keeps what it lands on; only its own intervals can cover clips.
        let stacks = |row: usize| layers && !basis.rows[row].instrument;
        let mut rectangle = Vec::new();
        if let Some(mut layout) = layout.filter(|layout| layout.rectangular) {
            let (measured, quarters) = copied;
            let mut audio_end = None;
            for row in layout.top..layout.top + layout.height {
                let time = if basis.rows[row].instrument {
                    midi_time.expect("MIDI rectangle")
                } else {
                    // The width lasts as the row's tempo mode keeps the spacing of its pieces.
                    let end = spaced_start(
                        &basis.tempo,
                        basis.rows[row].mode,
                        layout.time.start,
                        i128::from(layout.time.len()),
                        quarters,
                        measured,
                    )?;
                    audio_end = audio_end.max(Some(end));
                    Span::new(layout.time.start, end)?
                };
                if !stacks(row) {
                    rectangle.push((row, time));
                }
            }
            layout.time = match audio_end {
                Some(end) => Span::new(layout.time.start, end)?,
                None => midi_time.expect("MIDI rectangle"),
            };
            self.result_range = Some(layout);
        }
        // Audio that follows the tempo can end past the rectangle it was copied as.
        let pieces = self
            .outputs
            .iter()
            .map(|output| (output.piece.row, output.piece.time));
        self.replaced = basis.replacements(rectangle.into_iter().chain(pieces), source, None);
        if layers {
            self.stack(basis)?;
        }
        Ok(())
    }

    /// Raises placed audio above the highest clip it lands on, keeping the order
    /// within each row's group, and leaves those clips whole.
    fn stack(&mut self, basis: &EditBasis) -> Result<(), EditError> {
        let mut tops = HashMap::<usize, u64>::new();
        self.replaced.retain(|&(position, _)| {
            if basis.rows[position.row].instrument {
                return true;
            }
            let layer = basis.entry(position).layer;
            let top = tops.entry(position.row).or_insert(layer);
            *top = (*top).max(layer);
            false
        });
        for (row, top) in tops {
            let floor = self
                .outputs
                .iter()
                .filter(|output| output.piece.row == row)
                .filter_map(|output| match &output.piece.sound.kind {
                    SoundKind::Wav { layer, .. } => Some(*layer),
                    SoundKind::Midi { .. } => None,
                })
                .min()
                .unwrap_or_default();
            for output in &mut self.outputs {
                if output.piece.row == row
                    && let SoundKind::Wav { layer, .. } = &mut output.piece.sound.kind
                {
                    *layer = top
                        .checked_add(1)
                        .and_then(|base| base.checked_add(*layer - floor))
                        .ok_or(EditError::Exhausted)?;
                }
            }
        }
        Ok(())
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
            // Destination cuts are merged, and disjoint from the (at most one) source cut.
            let cuts = masks[..split]
                .iter()
                .map(|&(_, span)| span)
                .chain(from.map(|(_, hit)| hit.time))
                .chain(masks[split..].iter().map(|&(_, span)| span));
            let mut start = piece.time.start;
            // Preserve the original MIDI ID on the leading source fragment,
            // including when the leading fragment itself is being moved.
            let moves_head = moving
                && piece.sound.kind.is_midi()
                && from.is_some_and(|(_, hit)| hit.time.start == piece.time.start);
            let mut retain_id = !moves_head;
            for (left, right) in cuts
                .map(|span| (span.start, span.end))
                .chain([(piece.time.end, piece.time.end)])
            {
                if start < left && piece.has_audio(Span { start, end: left }) {
                    self.outputs.push(Output {
                        piece: piece.slice(Span { start, end: left }, &basis.tempo)?,
                        keep_id: retain_id,
                        result: false,
                    });
                    retain_id = false;
                }
                start = right;
            }
            if moving
                && !moves_head
                && !retain_id
                && let Some((output, _)) = from
            {
                // Move placements are staged in source-hit order, before survivors.
                self.outputs[output].keep_id = false;
            }
        }
        Ok(())
    }

    /// Audio moved together with its crossfade partner stays joined to it, wherever the
    /// tempo puts the left clip's end. `crossfades` join outputs that abutted before.
    fn keep_joined(
        &mut self,
        crossfades: &[Crossfade],
        basis: &EditBasis,
        sources: &EditSources<'_>,
    ) -> Result<(), EditError> {
        if crossfades.is_empty() {
            return Ok(());
        }
        let indices: HashMap<_, _> = self
            .outputs
            .iter()
            .enumerate()
            .map(|(ix, output)| (output.piece.sound.id, ix))
            .collect();
        let mut joins: Vec<_> = crossfades
            .iter()
            .filter_map(|fade| Some((*indices.get(&fade.left)?, *indices.get(&fade.right)?)))
            .collect();
        // Left to right, so a chain of transitions follows its first clip.
        joins.sort_unstable_by_key(|&(left, _)| self.outputs[left].piece.time.start);
        for (left, right) in joins {
            let end = self.outputs[left].piece.time.end;
            let piece = &mut self.outputs[right].piece;
            if piece.time.start != end {
                let mode = basis.rows[piece.row].mode;
                piece.relocate(end, mode, sources, &basis.tempo)?;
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
        let mut previous: Option<&Piece<'_>> = None;
        for output in &self.outputs {
            let piece = &output.piece;
            // Audio clips may stack; instrument parts may not.
            if basis.rows[piece.row].instrument
                && previous
                    .is_some_and(|last| last.row == piece.row && last.time.end > piece.time.start)
            {
                return Err(EditError::Invalid);
            }
            if basis.rows[piece.row].instrument != piece.sound.kind.is_midi() {
                return Err(EditError::TrackBounds);
            }
            piece.validate(sources)?;
            previous = Some(piece);
        }
        // Clips outside the delta stay put; no instrument part may intersect an output.
        let masks = self
            .outputs
            .iter()
            .filter(|output| basis.rows[output.piece.row].instrument)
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
            fade_changes: Vec::new(),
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
        let track_fades = !session.crossfades().is_empty()
            || matches!(
                self.fade_intent,
                FadeIntent::Comp { .. } | FadeIntent::Set { .. }
            )
            || matches!(self.fade_intent, FadeIntent::Paste(fades) if !fades.is_empty())
            || before.iter().any(|(clip, _)| {
                clip.fades()
                    .is_some_and(|(a, b)| a != Time::ZERO || b != Time::ZERO)
            });
        let mut placements = Vec::with_capacity(if track_fades { self.outputs.len() } else { 0 });
        let mut next_clip = session.next_clip;
        let mut next_event = session.next_event;
        let mut names = None;
        let mut result = self.aligned_results;
        for output in self.outputs {
            let Piece { sound, row, time } = output.piece;
            let (id, name) = if output.keep_id {
                (sound.id, Arc::clone(sound.name))
            } else {
                let id = ClipId::Project(next_id(&mut next_clip)?);
                let names = names.get_or_insert_with(|| {
                    Names::new(session.clips().iter().map(|clip| clip.shared_name()))
                });
                (id, names.reserve(Arc::clone(sound.name)))
            };
            let mut muted = false;
            let (span, material, value) = match sound.kind {
                SoundKind::Wav {
                    media,
                    take,
                    gain,
                    placement,
                    warp,
                    fades: [fade_in_ticks, fade_out_ticks],
                    layer,
                } => {
                    let rate_hz = sources
                        .media(media)
                        .ok_or(EditError::Invalid)?
                        .fingerprint()
                        .rate_hz();
                    (
                        ClipSpan::Wav {
                            time: time.range(),
                            placement,
                            warp,
                            rate_hz,
                            take,
                            fade_in_ticks,
                            fade_out_ticks,
                            layer,
                        },
                        Material::Wav(media),
                        gain,
                    )
                }
                SoundKind::Midi {
                    phrase,
                    source_start,
                    original_length,
                    velocity,
                    muted: part_muted,
                } => {
                    muted = part_muted;
                    let start = pulse(&basis.tempo, time.start)?;
                    let length = pulse(&basis.tempo, time.end)? - start;
                    let phrase = if output.keep_id && source_start == 0 && original_length == length
                    {
                        Arc::clone(phrase)
                    } else {
                        Arc::new(phrase.slice(
                            source_start..source_start + i128::from(length),
                            original_length,
                            output.keep_id,
                            &mut next_event,
                        )?)
                    };
                    (
                        midi::span(&basis.tempo, start, length)?,
                        Material::Midi(phrase),
                        velocity,
                    )
                }
            };
            if track_fades {
                placements.push(FadePlacement {
                    source: sound.id,
                    id,
                    result: output.result,
                });
            }
            after.push((
                Arc::new(Clip {
                    id,
                    channel: basis.rows[row].track,
                    name,
                    span,
                    material,
                    volume: Vec::new(),
                    muted,
                }),
                value,
            ));
            if output.result {
                result.push((row, time.start, id));
            }
        }
        after.sort_unstable_by_key(|(clip, _)| clip.id());
        result.sort_unstable();
        let fades = fades::reconcile(
            sources,
            self.action,
            self.fade_intent,
            &before,
            &after,
            &placements,
        )?;
        if let Some((previous, next)) = &fades.crossfades {
            for fade in previous.iter() {
                if next.iter().any(|joined| joined.right == fade.right) {
                    continue;
                }
                basis.unlink(sources, fade.right, &mut before, &mut after)?;
            }
        }
        // Measured after unlinking, which can add a held clip to both sides.
        let new_end = after
            .iter()
            .filter_map(|(clip, _)| clip.time_range())
            .map(|time| time.end)
            .max()
            .unwrap_or(Time::ZERO);
        // Without a track that sounds its overlaps, no edit can exceed the voice limits.
        if session.channels().iter().any(Channel::play_overlaps) {
            let crossfades = fades
                .crossfades
                .as_ref()
                .map_or(session.crossfades(), |(_, next)| next);
            let mut removed = before.iter().peekable();
            let kept = session
                .clips()
                .iter()
                .filter(|clip| removed.next_if(|(old, _)| old.id() == clip.id()).is_none())
                .map(Arc::as_ref);
            check_layers(
                session.channels(),
                kept.chain(after.iter().map(|(clip, _)| clip.as_ref())),
                crossfades,
            )?;
        }
        Ok(ClipDelta {
            action: self.action,
            after_end: remaining_end(session, &before, new_end),
            before_end: session.end_time(),
            before,
            after,
            next_clip,
            next_event,
            input_ids: self.input_ids,
            result_ids: result.into_iter().map(|(_, _, id)| id).collect(),
            input_range: self.input_range.map(|layout| basis.range_selection(layout)),
            result_range: self
                .result_range
                .map(|layout| basis.range_selection(layout)),
            replacement_count,
            fades,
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
        let plan = self.calculate(session, edit)?;
        let mut preview = plan.preview(self);
        if matches!(plan.fade_intent, FadeIntent::Set { .. })
            || !session.crossfades().is_empty()
            || session.channels().iter().any(Channel::play_overlaps)
            || plan.originals.iter().any(|&pos| {
                session.clips()[self.entry(pos).clip_index]
                    .fades()
                    .is_some_and(|(a, b)| a != Time::ZERO || b != Time::ZERO)
            })
            || matches!(plan.fade_intent, FadeIntent::Paste(fades) if !fades.is_empty())
        {
            let delta = plan.into_delta(self, &EditSources::existing(session))?;
            preview.changed = !delta.before.is_empty()
                || !delta.after.is_empty()
                || delta.fades.crossfades.is_some();
            preview.fade_changes = delta.fades.affected;
        }
        Ok(preview)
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

    /// Entries of a row that intersect `mask`, in column order. Binary search skips
    /// the prefix that ends before it.
    fn overlapping(&self, row: usize, mask: Span) -> impl Iterator<Item = (usize, Span)> + '_ {
        let clips = &self.rows[row].clips;
        let first = clips.partition_point(|clip| clip.reach <= mask.start);
        clips[first..]
            .iter()
            .take_while(move |clip| clip.time.start < mask.end)
            .enumerate()
            .filter_map(move |(ix, clip)| Some((first + ix, clip.time.intersection(mask)?)))
    }

    /// Reports each clip's covered intervals once, merged and in position order.
    fn intersections(
        &self,
        masks: impl IntoIterator<Item = (usize, Span)>,
        mut hit: impl FnMut(Position, Span),
    ) {
        // Merging the masks first keeps a placed stack over a stack from collecting every pair.
        let mut covered: Vec<_> = masks.into_iter().collect();
        covered.sort_unstable_by_key(|&(row, mask)| (row, mask.start));
        covered.dedup_by(|next, last| {
            let merges = next.0 == last.0 && next.1.start <= last.1.end;
            if merges {
                last.1.end = last.1.end.max(next.1.end);
            }
            merges
        });
        let mut found = Vec::new();
        for (row, mask) in covered {
            found.extend(
                self.overlapping(row, mask)
                    .map(|(column, time)| (Position { row, column }, time)),
            );
        }
        found.sort_unstable_by_key(|&(position, time)| (position, time.start));
        for (position, time) in found {
            hit(position, time);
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
                if start < end {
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
        layers: bool,
    ) -> Result<Plan<'a>, EditError> {
        let mut plan = Plan::new(action);
        let Picking { layout, hits } = picking;
        if action == ClipAction::Move && layout.top == to.top && layout.time.start == to.time.start
        {
            return Ok(plan);
        }
        plan.input_range = layout.rectangular.then_some(layout);
        let moving = action == ClipAction::Move;
        let source_rows = &self.rows[layout.top..layout.top + layout.height];
        if layout.rectangular
            && source_rows
                .iter()
                .zip(&self.rows[to.top..])
                .any(|(from, to)| from.instrument != to.instrument)
        {
            return Err(EditError::TrackBounds);
        }
        let pulse_delta = if source_rows.iter().any(|row| row.instrument) {
            i128::from(pulse(&self.tempo, to.time.start)?)
                - i128::from(pulse(&self.tempo, layout.time.start)?)
        } else {
            0
        };
        let shift = |time: Span| {
            pulse_span(
                &self.tempo,
                shift_pulse(pulse(&self.tempo, time.start)?, pulse_delta)?,
                shift_pulse(pulse(&self.tempo, time.end)?, pulse_delta)?,
            )
        };
        let midi_time = if layout.rectangular && source_rows.iter().any(|row| row.instrument) {
            Some(shift(layout.time)?)
        } else {
            None
        };
        if moving
            && layout.top == to.top
            && pulse_delta == 0
            && source_rows.iter().all(|row| row.instrument)
        {
            return Ok(plan);
        }
        let sources = EditSources::existing(session);
        for hit in &hits {
            let mut piece = self
                .piece(session, hit.position)?
                .slice(hit.time, &self.tempo)?;
            plan.input_ids.push(piece.sound.id);
            piece.row = to.top + (piece.row - layout.top);
            let row = &self.rows[piece.row];
            if row.instrument != piece.sound.kind.is_midi() {
                return Err(EditError::TrackBounds);
            }
            if row.instrument {
                piece.time = shift(piece.time)?;
            } else {
                let start = spaced_start(
                    &self.tempo,
                    row.mode,
                    to.time.start,
                    difference(hit.time.start, layout.time.start),
                    self.tempo.beat_at(hit.time.start) - self.tempo.beat_at(layout.time.start),
                    &self.tempo,
                )?;
                if start != piece.time.start || row.mode != self.rows[hit.position.row].mode {
                    piece.relocate(start, row.mode, &sources, &self.tempo)?;
                }
            }
            plan.add(piece, moving, true);
        }
        if !session.crossfades().is_empty() {
            let spans: HashMap<_, _> = plan
                .input_ids
                .iter()
                .copied()
                .zip(hits.iter().map(|hit| hit.time))
                .collect();
            let abutting: Vec<_> = session
                .crossfades()
                .iter()
                .copied()
                .filter(|fade| {
                    spans
                        .get(&fade.left)
                        .zip(spans.get(&fade.right))
                        .is_some_and(|(left, right)| left.end == right.start)
                })
                .collect();
            plan.keep_joined(&abutting, self, &sources)?;
        }
        let source = if moving { &hits[..] } else { &[] };
        let quarters = self.tempo.beat_at(layout.time.end) - self.tempo.beat_at(layout.time.start);
        plan.place(
            self,
            Some(to),
            (&self.tempo, quarters),
            midi_time,
            source,
            layers,
        )?;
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
                let picking = self.pick(selection)?.nonempty()?;
                let row = self.track(*track, picking.layout.height)?;
                let to = picking.layout.at(row, *at)?;
                self.transfer(session, ClipAction::Move, picking, to, edit.layers)?
            }
            Operation::Duplicate(selection) => {
                let picking = self.pick(selection)?.nonempty()?;
                let to = picking
                    .layout
                    .at(picking.layout.top, picking.layout.time.end)?;
                self.transfer(session, ClipAction::Duplicate, picking, to, edit.layers)?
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
                if !content.matches_rows(|row| self.rows[layout.top + row].instrument) {
                    return Err(EditError::TrackBounds);
                }
                let midi_at = pulse(&self.tempo, *at)?;
                let midi_time = content
                    .midi_width
                    .map(|width| {
                        pulse_span(
                            &self.tempo,
                            midi_at,
                            shift_pulse(midi_at, i128::from(width))?,
                        )
                    })
                    .transpose()?;
                let mut plan = Plan::new(ClipAction::Paste);
                plan.fade_intent = FadeIntent::Paste(&content.crossfades);
                let sources = EditSources::existing(session);
                for copied in &content.pieces {
                    let row = layout.top + copied.row;
                    let sound = copied.sound.borrowed();
                    let piece = match &sound.kind {
                        SoundKind::Midi { .. } => {
                            let start = shift_pulse(midi_at, i128::from(copied.offset))?;
                            let time = pulse_span(
                                &self.tempo,
                                start,
                                shift_pulse(start, i128::from(copied.length))?,
                            )?;
                            Piece { sound, row, time }
                        }
                        SoundKind::Wav { placement, .. } => {
                            let mode = self.rows[row].mode;
                            let ticks = i128::from(copied.offset);
                            let start = match copied.quarters {
                                Some(quarters)
                                    if !matches!(
                                        placement.anchor(),
                                        AudioAnchor::Pinned { .. }
                                    ) =>
                                {
                                    spaced_start(
                                        &self.tempo,
                                        mode,
                                        *at,
                                        ticks,
                                        quarters,
                                        &content.tempo,
                                    )?
                                }
                                _ => offset(*at, ticks)?,
                            };
                            let time = Span::starting(start, copied.length)?;
                            let mut piece = Piece { sound, row, time };
                            piece.relocate(start, mode, &sources, &self.tempo)?;
                            piece
                        }
                    };
                    plan.add(piece, false, true);
                }
                plan.keep_joined(&content.crossfades, self, &sources)?;
                plan.place(
                    self,
                    Some(layout),
                    (&content.tempo, content.quarters),
                    midi_time,
                    &[],
                    edit.layers,
                )?;
                plan.retain_survivors(self, session, &[])?;
                plan
            }
            Operation::SetFades {
                clip,
                fade_in,
                fade_out,
            } => {
                let mut plan = Plan::new(ClipAction::Fade);
                let position = self.position(*clip)?;
                let mut piece = self.piece(session, position)?;
                let SoundKind::Wav { fades, .. } = &mut piece.sound.kind else {
                    return Err(EditError::FadeBounds);
                };
                let next = [fade_in.ticks(), fade_out.ticks()];
                if session.crossfades().iter().any(|fade| {
                    (fade.left == *clip
                        && *fade_out == Time::ZERO
                        && next[0] > piece.time.len() - fade.before_ticks)
                        || (fade.right == *clip
                            && *fade_in == Time::ZERO
                            && next[1] > piece.time.len() - fade.after_ticks)
                }) {
                    return Err(EditError::FadeBounds);
                }
                if *fades != next {
                    *fades = next;
                    plan.originals.push(position);
                    plan.input_ids.push(*clip);
                    plan.add(piece, true, true);
                }
                plan
            }
            Operation::SetCrossfade {
                left,
                right,
                duration,
            } => {
                let mut plan = Plan::new(ClipAction::Crossfade);
                session
                    .fade_edges(*left, *right)
                    .ok_or(EditError::CrossfadeBoundary)?;
                let previous = session
                    .crossfades()
                    .binary_search_by_key(&(*left, *right), |fade| fade.pair())
                    .ok()
                    .map_or(Time::ZERO, |ix| session.crossfades()[ix].duration());
                if previous == *duration {
                    return Ok(plan);
                }
                plan.fade_intent = FadeIntent::Set {
                    left: *left,
                    right: *right,
                    duration: duration.ticks(),
                };
                for (id, edge) in [(*left, 1), (*right, 0)] {
                    plan.input_ids.push(id);
                    let position = self.position(id)?;
                    let mut piece = self.piece(session, position)?;
                    plan.aligned_results.push((piece.row, piece.time.start, id));
                    if *duration != Time::ZERO
                        && let SoundKind::Wav { fades, .. } = &mut piece.sound.kind
                        && fades[edge] != 0
                    {
                        fades[edge] = 0;
                        plan.originals.push(position);
                        plan.add(piece, true, false);
                    }
                }
                plan.originals.sort_unstable();
                plan
            }
            Operation::Delete(selection) => {
                let Picking { layout, hits } = self.pick(selection)?.nonempty()?;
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
                let at = self.snap_at(piece.row, *at)?;
                let time = match edge {
                    Edge::Start => Span::new(at, old.end)?,
                    Edge::End => Span::new(old.start, at)?,
                };
                if time != old {
                    plan.input_ids.push(*clip);
                    let mut trimmed = piece.slice(time, &self.tempo)?;
                    let time = trimmed.time;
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
                    if edit.layers
                        && let SoundKind::Wav { layer, .. } = &mut trimmed.sound.kind
                    {
                        // Raise the clip only if something it newly reaches would hide it.
                        let index = self.entry(position).clip_index;
                        let own = (*layer, time.start, index);
                        let above = plan.replaced.iter().any(|&(other, _)| {
                            let entry = self.entry(other);
                            (entry.layer, entry.time.start, entry.clip_index) > own
                        });
                        if above {
                            let top = plan
                                .replaced
                                .iter()
                                .map(|&(other, _)| self.entry(other).layer)
                                .max()
                                .unwrap_or_default();
                            *layer = top.checked_add(1).ok_or(EditError::Exhausted)?;
                        }
                        plan.replaced.clear();
                    }
                    plan.add(trimmed, true, true);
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
                    let cut = self.snap_at(hit.position.row, *at)?;
                    if hit.time.start < *at
                        && *at < hit.time.end
                        && !(hit.time.start < cut && cut < hit.time.end)
                    {
                        return Err(EditError::ClipBounds);
                    }
                    if hit.time.start < cut && cut < hit.time.end {
                        let piece = self.piece(session, hit.position)?;
                        plan.originals.push(hit.position);
                        plan.input_ids.push(piece.sound.id);
                        plan.add(
                            piece.slice(
                                Span {
                                    start: hit.time.start,
                                    end: cut,
                                },
                                &self.tempo,
                            )?,
                            true,
                            false,
                        );
                        plan.add(
                            piece.slice(
                                Span {
                                    start: cut,
                                    end: hit.time.end,
                                },
                                &self.tempo,
                            )?,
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
                            piece.slice(
                                Span {
                                    start: old.start,
                                    end: hit.time.start,
                                },
                                &self.tempo,
                            )?,
                            true,
                            false,
                        );
                    }
                    plan.add(piece.slice(hit.time, &self.tempo)?, !left, true);
                    if hit.time.end < old.end {
                        plan.add(
                            piece.slice(
                                Span {
                                    start: hit.time.end,
                                    end: old.end,
                                },
                                &self.tempo,
                            )?,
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

impl EditBasis {
    /// Re-anchors a clip that lost the transition holding it, joining it to the delta if the
    /// edit did not touch it otherwise.
    fn unlink(
        &self,
        sources: &EditSources<'_>,
        id: ClipId,
        before: &mut Vec<(Arc<Clip>, f32)>,
        after: &mut Vec<(Arc<Clip>, f32)>,
    ) -> Result<(), EditError> {
        let session = sources.session;
        let found = after.binary_search_by_key(&id, |(clip, _)| clip.id());
        let current = match found {
            Ok(ix) => &after[ix].0,
            // Removed by this edit.
            Err(_)
                if before
                    .binary_search_by_key(&id, |(clip, _)| clip.id())
                    .is_ok() =>
            {
                return Ok(());
            }
            Err(_) => match session.clips().binary_search_by_key(&id, |clip| clip.id()) {
                Ok(ix) => &session.clips()[ix],
                Err(_) => return Ok(()),
            },
        };
        let (
            Material::Wav(media),
            ClipSpan::Wav {
                time, placement, ..
            },
        ) = (&current.material, &current.span)
        else {
            return Ok(());
        };
        let mode = self.rows[self.track(current.channel(), 1)?].mode;
        let file = sources
            .media(*media)
            .ok_or(EditError::Invalid)?
            .file_timing();
        let failed = |error| warp_error(id, error);
        let Some((placement, warp)) =
            settled(placement, time.start, mode, file, &self.tempo).map_err(failed)?
        else {
            return Ok(());
        };
        let heard = warp.song_range(placement.source()).map_err(failed)?;
        let mut clip = Clip::clone(current);
        if let ClipSpan::Wav {
            time,
            placement: placed,
            warp: clock,
            ..
        } = &mut clip.span
        {
            *time = heard;
            *placed = placement;
            *clock = warp;
        }
        match found {
            Ok(ix) => after[ix].0 = Arc::new(clip),
            Err(ix) => {
                let gain = session.value(clip.param()).ok_or(EditError::Invalid)?;
                let original = Arc::clone(current);
                let at = before.partition_point(|(clip, _)| clip.id() < id);
                before.insert(at, (original, gain));
                after.insert(ix, (Arc::new(clip), gain));
            }
        }
        Ok(())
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
        let delta = plan.into_delta(&basis, &EditSources::existing(self))?;
        Ok((!delta.before.is_empty()
            || !delta.after.is_empty()
            || delta.fades.crossfades.is_some())
        .then_some(delta))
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
        let mut track_count = 0;
        for (take, range) in targets {
            track_count += 1;
            let row = basis.track(take.track(), 1)?;
            let time = Span::new(range.start, range.end)?;
            let channel = self
                .channel(take.track())
                .filter(|channel| channel.is_audio_track())
                .ok_or(EditError::TrackBounds)?;
            let lane = take.time_range();
            let piece = Piece {
                sound: Sound {
                    id: ClipId::Project(self.next_clip),
                    name: &channel.name,
                    kind: SoundKind::Wav {
                        media: take.media(),
                        take: Some(take.id()),
                        gain: take.gain_db(),
                        fades: [0; 2],
                        layer: 0,
                        placement: take.placement().clone(),
                        warp: take.audio_warp().clone(),
                    },
                },
                row,
                time: Span::new(lane.start, lane.end)?,
            };
            if time.start < piece.time.start || time.end > piece.time.end {
                return Err(EditError::ClipBounds);
            }
            let mut start = time.start;
            if action == ClipAction::Comp {
                // Keep already matching pieces (and their IDs) even when the swipe also
                // covers gaps or different takes.
                for (column, overlap) in basis.overlapping(row, time) {
                    let entry = basis.entry(Position { row, column });
                    let clip = &self.clips[entry.clip_index];
                    if self.value(clip.param()) != Some(take.gain_db())
                        || take.active_range(clip).as_ref() != Some(&entry.time.range())
                        // A stacked clip is replaced, so only the take remains here.
                        || basis.overlapping(row, overlap).nth(1).is_some()
                    {
                        continue;
                    }
                    if start < overlap.start {
                        plan.add(
                            piece.slice(
                                Span {
                                    start,
                                    end: overlap.start,
                                },
                                &basis.tempo,
                            )?,
                            false,
                            true,
                        );
                    }
                    start = overlap.end;
                }
            }
            if start < time.end {
                plan.add(
                    piece.slice(
                        Span {
                            start,
                            end: time.end,
                        },
                        &basis.tempo,
                    )?,
                    false,
                    true,
                );
            }
        }
        if plan.is_empty() {
            return Ok(None);
        }
        if action == ClipAction::Comp {
            plan.fade_intent = FadeIntent::Comp { track_count };
        }
        plan.outputs
            .sort_unstable_by_key(|out| (out.piece.row, out.piece.time.start));
        plan.place(&basis, None, (&basis.tempo, 0.), None, &[], false)?;
        let mut originals = Vec::new();
        for &(position, time) in &plan.replaced {
            let clip = &self.clips[basis.entry(position).clip_index];
            let piece = basis.piece(self, position)?.slice(time, &basis.tempo)?;
            let heard = piece.time;
            let SoundKind::Wav {
                media,
                placement,
                warp,
                gain,
                ..
            } = piece.sound.kind
            else {
                return Err(EditError::TrackBounds);
            };
            let active = clip
                .take_id()
                .and_then(|id| self.take(id))
                .filter(|take| take.gain_db() == gain)
                .and_then(|take| take.active_range(clip));
            if active.is_some_and(|active| active.start <= time.start && active.end >= time.end) {
                continue;
            }
            // A lane stands alone, even when its clip was held by a transition.
            let file = self.media(media).ok_or(EditError::Invalid)?.file_timing();
            let mode = basis.rows[position.row].mode;
            let (placement, warp) = match settled(&placement, heard.start, mode, file, &basis.tempo)
                .map_err(|error| warp_error(clip.id(), error))?
            {
                Some(moved) => moved,
                None => (placement, warp),
            };
            originals.push(Take {
                id: TakeId(next_id(next_take)?),
                track: clip.channel(),
                media,
                time: heard.range(),
                placement,
                warp,
                gain_db: gain,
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
        if !removed.is_empty() || !added.is_empty() {
            let mut merged = Vec::with_capacity(self.clips.len() - removed.len() + added.len());
            let mut removed = removed.iter().peekable();
            let mut added = added.iter().peekable();
            let clips = Arc::make_mut(&mut self.clips);
            let values = &mut Arc::make_mut(&mut self.mix).values;
            for clip in std::mem::take(clips) {
                while let Some((added, gain)) = added.next_if(|(item, _)| item.id() <= clip.id()) {
                    values.insert(added.param(), *gain);
                    merged.push(Arc::clone(added));
                }
                if removed
                    .next_if(|(item, _)| item.id() == clip.id())
                    .is_none()
                {
                    merged.push(clip);
                } else if merged.last().is_none_or(|item| item.id() != clip.id()) {
                    values.remove(&clip.param());
                }
            }
            merged.extend(added.map(|(clip, gain)| {
                values.insert(clip.param(), *gain);
                Arc::clone(clip)
            }));
            *clips = merged;
        }
        if let Some((before, after)) = &delta.fades.crossfades {
            self.crossfades = Arc::clone(if forward { after } else { before });
        }
        self.end_time = end;
        self.next_clip = self.next_clip.max(delta.next_clip);
        self.next_event = self.next_event.max(delta.next_event);
    }
}

#[cfg(test)]
mod tests;
