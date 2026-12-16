use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    hash::Hash,
    mem::size_of,
    ops::Range,
    sync::Arc,
};

use rtrb::{Consumer, Producer, PushError, RingBuffer};

use crate::{
    MAX_TRACKS, MediaKey, SourceChannels, SourceOpener, SourceReader, TrackPlan, frame_at,
    render::{Coefficients, Gate, RenderPipe, Signals},
    signed_frame_at,
};

pub(crate) const PAGE_FRAMES: usize = 2048;
pub(crate) const PAGE_COUNT: usize = 8;
const PREROLL: usize = 4;
const CACHE_PAGES: usize = (64 * 1024 * 1024) / size_of::<[[f32; 2]; PAGE_FRAMES]>();
const READER_LIMIT: usize = 128;

#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
    pub clip_slot: usize,
    pub mono: bool,
}

pub(crate) struct Page {
    pub epoch: u64,
    pub first: u64,
    pub next: u64,
    pub len: usize,
    pub eof: bool,
    pub loop_range: Option<Range<u64>>,
    pub controls: Option<Arc<Coefficients>>,
    pub samples: Vec<[f32; 2]>,
    pub spans: Vec<Span>,
    pub span_starts: [usize; MAX_TRACKS + 1],
}

impl Page {
    fn new() -> Self {
        Self {
            epoch: 0,
            first: 0,
            next: 0,
            len: 0,
            eof: false,
            loop_range: None,
            controls: None,
            samples: Vec::new(),
            spans: Vec::new(),
            span_starts: [0; MAX_TRACKS + 1],
        }
    }

    pub fn position(&self, offset: usize) -> u64 {
        if offset == self.len {
            return self.next;
        }
        if let Some(range) = &self.loop_range {
            return range.start
                + (self.first - range.start + offset as u64) % (range.end - range.start);
        }
        self.first + offset as u64
    }
}

pub(crate) struct DiskPipe {
    ready: Producer<Box<Page>>,
    recycle: Consumer<Box<Page>>,
    free: VecDeque<Box<Page>>,
    held: Option<Box<Page>>,
}

pub(crate) fn pipes() -> (DiskPipe, RenderPipe) {
    let (write, read) = RingBuffer::new(PAGE_COUNT);
    let (give, take) = RingBuffer::new(PAGE_COUNT);
    (
        DiskPipe {
            ready: write,
            recycle: take,
            free: (0..PAGE_COUNT).map(|_| Box::new(Page::new())).collect(),
            held: None,
        },
        RenderPipe {
            ready: read,
            recycle: give,
        },
    )
}

struct Clip {
    output: Range<u64>,
    source: Range<u64>,
    source_duration: u64,
    media: MediaKey,
    slot: usize,
    mono: bool,
}

pub(crate) struct Prepared {
    tracks: Vec<Vec<Clip>>,
    pub end: u64,
    pub rate_hz: u32,
    pub controls: Arc<Coefficients>,
}

impl Prepared {
    pub fn new(tracks: &[TrackPlan], rate_hz: u32, controls: Arc<Coefficients>) -> Self {
        let mut slot = 0;
        let end = tracks
            .iter()
            .filter_map(|track| track.clips.last())
            .map(|clip| frame_at(clip.range_ticks.end, rate_hz))
            .max()
            .unwrap_or_default();
        let tracks = tracks
            .iter()
            .map(|track| {
                track
                    .clips
                    .iter()
                    .filter_map(|clip| {
                        let clip_slot = slot;
                        slot += 1;
                        let start = frame_at(clip.range_ticks.start, rate_hz);
                        let end = frame_at(clip.range_ticks.end, rate_hz);
                        if start == end {
                            return None;
                        }
                        // Adjacent slices round the same source origin, so their output
                        // boundary also selects the same source frame on either side.
                        let origin = i128::from(clip.range_ticks.start)
                            - i128::from(clip.source_start_ticks);
                        let origin = signed_frame_at(origin, rate_hz);
                        let source_duration = frame_at(clip.source_duration_ticks, rate_hz);
                        let source_bound = |frame| {
                            (i128::from(frame) - origin).min(i128::from(source_duration)) as u64
                        };
                        Some(Clip {
                            output: start..end,
                            source: source_bound(start)..source_bound(end),
                            source_duration,
                            media: clip.media,
                            slot: clip_slot,
                            mono: clip.channels == SourceChannels::Mono,
                        })
                    })
                    .collect()
            })
            .collect();
        Self {
            tracks,
            end,
            rate_hz,
            controls,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReadEnd {
    Song,
    Until(u64),
    OpenEnded,
}

pub(crate) struct ReadRequest {
    pub epoch: u64,
    pub plan: Arc<Prepared>,
    pub opener: Arc<dyn SourceOpener>,
    pub at: u64,
    pub loop_range: Option<Range<u64>>,
    pub repeat_short: bool,
    pub end: ReadEnd,
}

struct Cursor {
    request: ReadRequest,
    at: u64,
    at_end: bool,
    produced: usize,
    indices: [usize; MAX_TRACKS],
    scanned_until: [u64; MAX_TRACKS],
}

impl Cursor {
    fn new(request: ReadRequest) -> Self {
        let at = request.at;
        let mut indices = [0; MAX_TRACKS];
        for (index, track) in indices.iter_mut().zip(&request.plan.tracks) {
            *index = track.partition_point(|clip| clip.output.end <= at);
        }
        Self {
            request,
            at,
            at_end: false,
            produced: 0,
            indices,
            scanned_until: [at; MAX_TRACKS],
        }
    }

    fn fill(
        &mut self,
        page: &mut Page,
        cache: &mut Cache,
        signals: &Signals,
    ) -> Result<(), ReadFailure> {
        let req = &self.request;
        let looping = req.loop_range.as_ref().filter(|range| self.at < range.end);
        // A seek before the loop plays the lead-in once; only a page starting inside may repeat.
        let repeating = looping.filter(|range| req.repeat_short && range.contains(&self.at));
        let end = match req.end {
            ReadEnd::Song => req.plan.end,
            ReadEnd::Until(end) => end,
            ReadEnd::OpenEnded => {
                u64::MAX / (crate::TICKS_PER_SECOND / u64::from(req.plan.rate_hz))
            }
        };
        let limit = looping.map_or(end, |range| range.end);
        let (first_len, second_len, len) = if let Some(range) = repeating {
            let length = (range.end - range.start) as usize;
            let tail = (range.end - self.at) as usize;
            (tail, length - tail, PAGE_FRAMES)
        } else {
            let length = (limit.saturating_sub(self.at)).min(PAGE_FRAMES as u64) as usize;
            (length, 0, length)
        };
        page.epoch = req.epoch;
        page.first = self.at;
        page.len = len;
        page.controls = Some(Arc::clone(&req.plan.controls));
        page.loop_range = repeating.cloned();
        page.next = if let Some(range) = repeating {
            range.start + (self.at - range.start + len as u64) % (range.end - range.start)
        } else {
            let next = self.at + len as u64;
            match looping {
                Some(range) if next == range.end => range.start,
                _ => next,
            }
        };
        page.eof = looping.is_none() && page.next == end;
        page.samples
            .resize(req.plan.tracks.len() * PAGE_FRAMES, [0.0; 2]);
        page.samples.fill([0.0; 2]);
        page.spans.clear();
        cache.checked.clear();
        let track_count = req.plan.tracks.len();
        for track in 0..track_count {
            page.span_starts[track] = page.spans.len();
            let samples = &mut page.samples[track * PAGE_FRAMES..][..PAGE_FRAMES];
            let mut read = TrackPage {
                clips: &req.plan.tracks[track],
                samples,
                spans: &mut page.spans,
                index: &mut self.indices[track],
                scanned_until: &mut self.scanned_until[track],
                cache,
                opener: req.opener.as_ref(),
                signals,
                epoch: req.epoch,
                rate_hz: req.plan.rate_hz,
            };
            read.fill(self.at, 0, first_len)?;
            if let Some(range) = repeating {
                read.fill(range.start, first_len, second_len)?;
                let period = first_len + second_len;
                let entries = page.span_starts[track]..read.spans.len();
                // Duplicate only the short period, never reread it from the source.
                let mut written = period;
                while written < len {
                    let count = written.min(len - written);
                    read.samples.copy_within(..count, written);
                    written += count;
                }
                if let [span] = &mut read.spans[entries.clone()]
                    && span.start == 0
                    && span.end == period
                {
                    span.end = len;
                } else if !entries.is_empty() {
                    let mut offset = period;
                    while offset < len {
                        for i in entries.clone() {
                            let span = read.spans[i];
                            if span.start + offset < len {
                                read.spans.push(Span {
                                    start: span.start + offset,
                                    end: (span.end + offset).min(len),
                                    ..span
                                });
                            }
                        }
                        offset += period;
                    }
                }
            }
        }
        page.span_starts[track_count] = page.spans.len();
        self.at = page.next;
        self.at_end = page.eof;
        Ok(())
    }
}

struct TrackPage<'a> {
    clips: &'a [Clip],
    samples: &'a mut [[f32; 2]],
    spans: &'a mut Vec<Span>,
    index: &'a mut usize,
    scanned_until: &'a mut u64,
    cache: &'a mut Cache,
    opener: &'a dyn SourceOpener,
    signals: &'a Signals,
    epoch: u64,
    rate_hz: u32,
}

impl TrackPage<'_> {
    fn fill(&mut self, first: u64, offset: usize, len: usize) -> Result<(), ReadFailure> {
        if len == 0 {
            return Ok(());
        }
        if first < *self.scanned_until {
            *self.index = self.clips.partition_point(|clip| clip.output.end <= first);
        }
        let end = first + len as u64;
        *self.scanned_until = end;
        while let Some(clip) = self.clips.get(*self.index) {
            if clip.output.start >= end {
                break;
            }
            let a = clip.output.start.max(first);
            let b = clip.output.end.min(end);
            if a < b {
                self.cache
                    .check(self.opener, clip.media, self.signals, self.epoch)?;
                let start = offset + (a - first) as usize;
                let end = offset + (b - first) as usize;
                let source_at = clip.source.start + (a - clip.output.start);
                let valid =
                    ((end - start) as u64).min(clip.source.end.saturating_sub(source_at)) as usize;
                self.cache.copy(
                    self.opener,
                    ReaderKey(clip.media, self.rate_hz),
                    source_at..clip.source_duration,
                    &mut self.samples[start..start + valid],
                    self.signals,
                    self.epoch,
                )?;
                self.spans.push(Span {
                    start,
                    end,
                    clip_slot: clip.slot,
                    mono: clip.mono,
                });
            }
            if clip.output.end > end {
                break;
            }
            *self.index += 1;
        }
        Ok(())
    }
}

enum ReadFailure {
    Superseded,
    Media(MediaKey, String),
}

fn read_failure(media: MediaKey, reason: impl std::fmt::Display) -> ReadFailure {
    ReadFailure::Media(
        media,
        format!(
            "Media {} is unavailable: {reason}. Restore the original and retry, or import the changed file as new media.",
            media.id
        ),
    )
}

struct Lru<K, V> {
    order: BTreeMap<u64, K>,
    values: HashMap<K, (u64, V)>,
    clock: u64,
    limit: usize,
}

impl<K: Copy + Eq + Hash, V> Lru<K, V> {
    fn new(limit: usize) -> Self {
        Self {
            order: BTreeMap::new(),
            values: HashMap::new(),
            clock: 0,
            limit,
        }
    }

    fn get(&mut self, key: K) -> Option<&mut V> {
        let (stamp, value) = self.values.get_mut(&key)?;
        self.order.remove(stamp);
        self.clock += 1;
        *stamp = self.clock;
        self.order.insert(*stamp, key);
        Some(value)
    }

    fn evict_if_full(&mut self) -> Option<V> {
        if self.values.len() < self.limit {
            return None;
        }
        let (_, old) = self.order.pop_first()?;
        self.values.remove(&old).map(|(_, value)| value)
    }

    fn insert(&mut self, key: K, value: V) -> &mut V {
        self.clock += 1;
        self.order.insert(self.clock, key);
        &mut self.values.entry(key).or_insert((self.clock, value)).1
    }

    fn retain(&mut self, mut keep: impl FnMut(K) -> bool) {
        self.values.retain(|key, (stamp, _)| {
            if keep(*key) {
                true
            } else {
                self.order.remove(stamp);
                false
            }
        });
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct ReaderKey(MediaKey, u32);

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct PageKey(ReaderKey, u64);

struct Cached {
    frames: Box<[[f32; 2]; PAGE_FRAMES]>,
    len: usize,
}

struct Cache {
    checked: HashSet<MediaKey>,
    readers: Lru<ReaderKey, Box<dyn SourceReader>>,
    pages: Lru<PageKey, Cached>,
    origin: Option<u64>,
}

impl Cache {
    fn new() -> Self {
        Self {
            checked: HashSet::new(),
            readers: Lru::new(READER_LIMIT),
            pages: Lru::new(CACHE_PAGES),
            origin: None,
        }
    }

    fn invalidate(&mut self, failed: MediaKey) {
        self.readers.retain(|ReaderKey(media, _)| media != failed);
        self.pages
            .retain(|PageKey(ReaderKey(media, _), _)| media != failed);
    }

    fn check(
        &mut self,
        opener: &dyn SourceOpener,
        media: MediaKey,
        signals: &Signals,
        epoch: u64,
    ) -> Result<(), ReadFailure> {
        if !signals.can_read(epoch) {
            return Err(ReadFailure::Superseded);
        }
        if self.checked.insert(media) {
            opener
                .validate(media)
                .map_err(|error| read_failure(media, error))?;
        }
        Ok(())
    }

    fn copy(
        &mut self,
        opener: &dyn SourceOpener,
        reader_key: ReaderKey,
        source: Range<u64>,
        mut out: &mut [[f32; 2]],
        signals: &Signals,
        epoch: u64,
    ) -> Result<(), ReadFailure> {
        let ReaderKey(media, rate_hz) = reader_key;
        let mut at = source.start;
        while !out.is_empty() {
            if !signals.can_read(epoch) {
                return Err(ReadFailure::Superseded);
            }
            let page_index = at / PAGE_FRAMES as u64;
            let key = PageKey(reader_key, page_index);
            let cached = if let Some(page) = self.pages.get(key) {
                page
            } else {
                let reader = if let Some(reader) = self.readers.get(reader_key) {
                    reader
                } else {
                    drop(self.readers.evict_if_full());
                    let reader = opener
                        .open(media, rate_hz)
                        .map_err(|error| read_failure(media, error))?;
                    self.readers.insert(reader_key, reader)
                };
                let mut frames = self
                    .pages
                    .evict_if_full()
                    .map_or_else(|| Box::new([[0.0; 2]; PAGE_FRAMES]), |old| old.frames);
                let first = page_index * PAGE_FRAMES as u64;
                let capacity = (source.end - first).min(PAGE_FRAMES as u64) as usize;
                let len = reader
                    .read_at(first, &mut frames[..capacity])
                    .map_err(|error| read_failure(media, error))?;
                if len > capacity {
                    return Err(read_failure(media, "invalid source frame count"));
                }
                self.pages.insert(key, Cached { frames, len })
            };
            let offset = (at % PAGE_FRAMES as u64) as usize;
            let count = out.len().min(PAGE_FRAMES - offset);
            if cached.len < offset + count {
                return Err(read_failure(
                    media,
                    "source ended before its declared duration",
                ));
            }
            out[..count].copy_from_slice(&cached.frames[offset..offset + count]);
            at += count as u64;
            out = &mut out[count..];
        }
        Ok(())
    }
}

pub(crate) struct DiskPump {
    cache: Cache,
    pipe: Option<DiskPipe>,
    cursor: Option<Cursor>,
    signals: Arc<Signals>,
}

impl DiskPump {
    pub fn new(signals: Arc<Signals>) -> Self {
        Self {
            cache: Cache::new(),
            pipe: None,
            cursor: None,
            signals,
        }
    }

    pub fn set_pipe(&mut self, pipe: Option<DiskPipe>) {
        self.pipe = pipe;
        self.cursor = None;
    }

    pub fn set_request(&mut self, request: Option<ReadRequest>) {
        if let Some(pipe) = &mut self.pipe
            && let Some(page) = pipe.held.take()
        {
            pipe.free.push_back(page);
        }
        self.cursor = request.map(Cursor::new);
    }

    pub fn reconcile(&mut self, origin: u64, active: Option<&HashSet<MediaKey>>, hz: Option<u32>) {
        let same = self.cache.origin == Some(origin);
        let keep = |ReaderKey(media, rate_hz)| {
            same && hz.is_none_or(|output_hz| output_hz == rate_hz)
                && active.is_none_or(|list| list.contains(&media))
        };
        self.cache.readers.retain(keep);
        self.cache.pages.retain(|PageKey(reader, _)| keep(reader));
        self.cache.origin = Some(origin);
    }

    pub fn has_read_work(&self) -> bool {
        self.cursor
            .as_ref()
            .is_some_and(|cursor| self.signals.can_read(cursor.request.epoch))
    }

    pub fn pump(&mut self) -> Result<bool, (u64, String)> {
        let (Some(pipe), Some(cursor)) = (&mut self.pipe, &mut self.cursor) else {
            return Ok(false);
        };
        while let Ok(page) = pipe.recycle.pop() {
            pipe.free.push_back(page);
        }
        let epoch = cursor.request.epoch;
        if !self.signals.can_read(epoch) {
            if let Some(page) = pipe.held.take() {
                pipe.free.push_back(page);
            }
            return Ok(false);
        }
        let mut wrote = false;
        if pipe.ready.slots() != 0 {
            let page = if let Some(page) = pipe.held.take() {
                Some(page)
            } else if !cursor.at_end
                && let Some(mut page) = pipe.free.pop_front()
            {
                match cursor.fill(&mut page, &mut self.cache, &self.signals) {
                    Ok(()) if self.signals.can_read(epoch) => Some(page),
                    Ok(()) | Err(ReadFailure::Superseded) => {
                        pipe.free.push_back(page);
                        return Ok(false);
                    }
                    Err(ReadFailure::Media(media, error)) => {
                        self.cache.invalidate(media);
                        pipe.free.push_back(page);
                        return Err((epoch, error));
                    }
                }
            } else {
                None
            };
            if let Some(page) = page {
                match pipe.ready.push(page) {
                    Ok(()) => {
                        wrote = true;
                        cursor.produced += 1;
                    }
                    Err(PushError::Full(page)) => pipe.held = Some(page),
                }
            }
        }
        // While running, the callback could drain the queue and mark it starved
        // after we count the ready pages. Only count once consumption is gated.
        if matches!(self.signals.state(), (current, Gate::Waiting | Gate::Starved) if current == epoch)
        {
            let ready = (PAGE_COUNT - pipe.ready.slots()).min(cursor.produced);
            if ready >= PREROLL || (ready != 0 && cursor.at_end && pipe.held.is_none()) {
                self.signals.open(epoch);
            }
        }
        Ok(wrote)
    }

    #[cfg(test)]
    pub fn cache_usage(&self) -> (usize, usize) {
        let pcm_bytes = self
            .cache
            .pages
            .values
            .values()
            .map(|(_, page)| size_of_val(page.frames.as_ref()))
            .sum();
        (self.cache.readers.values.len(), pcm_bytes)
    }
}

/// Reads the pages playback would read, on the calling thread.
pub(crate) struct PageReader {
    cursor: Cursor,
    cache: Cache,
    signals: Signals,
    page: Box<Page>,
}

impl PageReader {
    pub fn new(plan: Arc<Prepared>, opener: Arc<dyn SourceOpener>, at: u64) -> Self {
        // This reader owns its gate, so nothing else can supersede or stop the epoch.
        let signals = Signals::default();
        signals.request(1, Gate::Running);
        Self {
            cursor: Cursor::new(ReadRequest {
                epoch: 1,
                end: ReadEnd::Song,
                plan,
                opener,
                at,
                loop_range: None,
                repeat_short: false,
            }),
            cache: Cache::new(),
            signals,
            page: Box::new(Page::new()),
        }
    }

    /// Returns `None` once the cursor reaches the end of the last clip.
    pub fn next_page(&mut self) -> Result<Option<&Page>, String> {
        // `fill` would keep producing empty pages from a start at or past the end.
        if self.cursor.at >= self.cursor.request.plan.end {
            return Ok(None);
        }
        match self
            .cursor
            .fill(&mut self.page, &mut self.cache, &self.signals)
        {
            Ok(()) => Ok(Some(&self.page)),
            Err(ReadFailure::Media(_, message)) => Err(message),
            Err(ReadFailure::Superseded) => {
                Err("The export was interrupted while reading media.".into())
            }
        }
    }
}

pub(crate) fn is_prereading(gate: Gate) -> bool {
    matches!(gate, Gate::Waiting | Gate::Running | Gate::Starved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipPlan, MixState, SourceError, TICKS_PER_SECOND, TrackMix};

    struct Silence;

    impl SourceOpener for Silence {
        fn validate(&self, _: MediaKey) -> Result<(), SourceError> {
            Ok(())
        }

        fn open(&self, _: MediaKey, _: u32) -> Result<Box<dyn SourceReader>, SourceError> {
            Ok(Box::new(Self))
        }
    }

    impl SourceReader for Silence {
        fn read_at(&mut self, _: u64, out: &mut [[f32; 2]]) -> Result<usize, SourceError> {
            out.fill([0.0; 2]);
            Ok(out.len())
        }
    }

    #[test]
    fn full_track_page_pool_caps_pcm_at_sixteen_mib_and_reuses_buffers() {
        let tracks: Vec<_> = (0..128)
            .map(|id| TrackPlan {
                id,
                kind: crate::TrackKind::Audio,
                clips: vec![ClipPlan {
                    id,
                    media: MediaKey {
                        id: 1,
                        fingerprint: 1,
                    },
                    channels: SourceChannels::Stereo,
                    range_ticks: 0..TICKS_PER_SECOND,
                    source_start_ticks: 0,
                    source_duration_ticks: TICKS_PER_SECOND,
                }],
            })
            .collect();
        let mix = MixState {
            tracks: vec![TrackMix::default(); tracks.len()],
            clip_gains_db: vec![0.0; tracks.len()],
            ..MixState::default()
        };
        let plan = Prepared::new(&tracks, 48_000, Arc::new(Coefficients::new(&mix)));
        let signals = Arc::new(Signals::default());
        let mut disk = DiskPump::new(Arc::clone(&signals));
        let (pipe, mut render) = pipes();
        assert_eq!(pipe.ready.slots(), 8);
        assert_eq!(render.recycle.slots(), 8);
        disk.set_pipe(Some(pipe));
        disk.set_request(Some(ReadRequest {
            epoch: 1,
            end: ReadEnd::Song,
            plan: Arc::new(plan),
            opener: Arc::new(Silence),
            at: 0,
            loop_range: None,
            repeat_short: false,
        }));
        signals.request(1, Gate::Waiting);

        let mut buffers = HashSet::new();
        for pass in 0..2 {
            for _ in 0..8 {
                assert!(disk.pump().unwrap());
            }
            assert!(!disk.pump().unwrap());
            let mut pcm_bytes = 0;
            for _ in 0..8 {
                let page = render.ready.pop().unwrap();
                assert_eq!(page.len, 2048);
                assert_eq!(page.samples.len(), 128 * 2048);
                pcm_bytes += page.samples.capacity() * size_of::<[f32; 2]>();
                let buffer = page.samples.as_ptr();
                if pass == 0 {
                    assert!(buffers.insert(buffer));
                } else {
                    assert!(buffers.remove(&buffer));
                }
                assert!(render.recycle.push(page).is_ok());
            }
            assert_eq!(render.recycle.slots(), 0);
            assert_eq!(pcm_bytes, 16 * 1024 * 1024);
        }
    }
}
