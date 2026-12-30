use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    hash::Hash,
    mem::size_of,
    num::NonZeroU32,
    ops::Range,
    sync::{Arc, atomic::Ordering::Acquire},
};

mod audible;

pub(crate) use audible::{Blend, Voice, audible_spans};

use foil_dsp::piano::Piano;
use rtrb::{Consumer, Producer, PushError, RingBuffer};

use crate::{
    ClipSource, MAX_TRACKS, MediaKey, SourceChannels, SourceOpener, SourceReader, TrackPlan,
    audition::AuditionRead,
    frame_at,
    instrument::{EventKind, EventLayer, InstrumentScore, SourceEvent},
    piano::PreparedScore,
    range_render::RangeError,
    render::{Coefficients, Gate, RenderPipe, Signals},
    signed_frame_at,
};

pub(crate) const PAGE_FRAMES: usize = 2048;
pub(crate) const PAGE_COUNT: usize = 8;
pub(crate) const MAX_INSTRUMENT_PAGE_EVENTS: usize = 32768;
const PREROLL: usize = 4;
const CACHE_PAGES: usize = (64 * 1024 * 1024) / size_of::<[[f32; 2]; PAGE_FRAMES]>();
const READER_LIMIT: usize = 128;

#[derive(Clone, Copy)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
    pub clip_slot: usize,
    pub mono: bool,
    /// First and count of this span's further voices in `Page::auxiliary`.
    pub auxiliary: (usize, usize),
}

#[derive(Clone, Copy)]
pub(crate) struct Auxiliary {
    pub offset: usize,
    pub clip_slot: usize,
    pub mono: bool,
}

pub(crate) struct Page {
    pub epoch: u64,
    pub audition: bool,
    pub first: u64,
    pub next: u64,
    pub len: usize,
    pub eof: bool,
    pub loop_range: Option<Range<u64>>,
    pub song_end: u64,
    pub transport_loop: Option<Range<u64>>,
    pub controls: Option<Arc<Coefficients>>,
    pub retired_controls: Option<Arc<Coefficients>>,
    pub routing: Option<crate::render::EffectGraphs>,
    pub retired_routing: Option<crate::render::EffectGraphs>,
    pub layout_change: Option<LayoutChange>,
    pub samples: Vec<[f32; 2]>,
    pub auxiliary_samples: Vec<[f32; 2]>,
    pub auxiliary: Vec<Auxiliary>,
    pub spans: Vec<Span>,
    pub span_starts: [usize; MAX_TRACKS + 1],
    instrument_events: Vec<SourceEvent>,
    instrument_starts: [usize; MAX_TRACKS + 1],
    instrument_overflow: [u64; 2],
    recovery_events: Vec<SourceEvent>,
    recovery_starts: [usize; MAX_TRACKS + 1],
    recovery_overflow: [u64; 2],
}

impl Page {
    pub(crate) fn new() -> Self {
        Self {
            epoch: 0,
            audition: false,
            first: 0,
            next: 0,
            len: 0,
            eof: false,
            loop_range: None,
            song_end: 0,
            transport_loop: None,
            controls: None,
            retired_controls: None,
            routing: None,
            retired_routing: None,
            layout_change: None,
            samples: Vec::new(),
            auxiliary_samples: Vec::new(),
            auxiliary: Vec::new(),
            spans: Vec::new(),
            span_starts: [0; MAX_TRACKS + 1],
            instrument_events: Vec::new(),
            instrument_starts: [0; MAX_TRACKS + 1],
            instrument_overflow: [0; 2],
            recovery_events: Vec::new(),
            recovery_starts: [0; MAX_TRACKS + 1],
            recovery_overflow: [0; 2],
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

    pub(crate) fn instrument_events(&self, slot: usize) -> Option<&[SourceEvent]> {
        if self.instrument_overflow[slot / 64] & (1 << (slot % 64)) != 0 {
            return None;
        }
        Some(
            &self.instrument_events[self.instrument_starts[slot]..self.instrument_starts[slot + 1]],
        )
    }

    /// Replaces the ordinary offset-zero events after a dropout. An empty slice
    /// means this page already chases at entry (or has no Score for the slot).
    pub(crate) fn instrument_recovery(&self, slot: usize) -> Option<&[SourceEvent]> {
        if self.recovery_overflow[slot / 64] & (1 << (slot % 64)) != 0 {
            return None;
        }
        Some(&self.recovery_events[self.recovery_starts[slot]..self.recovery_starts[slot + 1]])
    }

    fn clear_instruments(&mut self) {
        self.instrument_events.clear();
        self.instrument_starts.fill(0);
        self.instrument_overflow.fill(0);
        self.recovery_events.clear();
        self.recovery_starts.fill(0);
        self.recovery_overflow.fill(0);
    }

    fn fill_recovery(&mut self, slot: usize, score: &InstrumentScore) {
        // Prepare even while Running: a page can already be queued when the
        // callback closes the gate, and the callback must not chase the score.
        let snapshot = score.chase(self.first);
        let start = self.recovery_events.len();
        let limit = start + crate::instrument::MAX_INSTRUMENT_EVENTS;
        if snapshot.len() < limit - start {
            self.recovery_events.push(SourceEvent {
                offset: 0,
                source: EventLayer::Score,
                event: EventKind::Release,
            });
            self.recovery_events.extend(snapshot);
            if score.append_chased(
                self.first..self.first + 1,
                0,
                &mut self.recovery_events,
                limit,
            ) {
                return;
            }
        }
        self.recovery_events.truncate(start);
        self.recovery_overflow[slot / 64] |= 1 << (slot % 64);
    }

    fn fill_instrument(
        &mut self,
        slot: usize,
        score: &InstrumentScore,
        chase: &InstrumentChase,
        mut entry: InstrumentEntry,
        prepare_recovery: bool,
    ) {
        let needs_recovery =
            prepare_recovery && self.len != 0 && matches!(entry, InstrumentEntry::Continue);
        let start = self.instrument_events.len();
        let limit = start + MAX_INSTRUMENT_PAGE_EVENTS;
        let mut offset = 0;
        while offset < self.len {
            let at = self.position(offset);
            let len = self.loop_range.as_ref().map_or(self.len - offset, |range| {
                (self.len - offset).min((range.end - at) as usize)
            });
            let snapshot = match entry {
                InstrumentEntry::Wrap => chase.looping.as_deref().unwrap_or(&chase.entry),
                InstrumentEntry::First | InstrumentEntry::Replace => &chase.entry,
                InstrumentEntry::Continue => &[],
            };
            let release = matches!(entry, InstrumentEntry::Wrap | InstrumentEntry::Replace);
            let events = &mut self.instrument_events;
            if snapshot.len() + usize::from(release) > limit - events.len() {
                break;
            }
            if release {
                events.push(SourceEvent {
                    offset: offset as u32,
                    source: EventLayer::Score,
                    event: EventKind::Release,
                });
            }
            events.extend(snapshot.iter().map(|&event| SourceEvent {
                offset: offset as u32,
                ..event
            }));
            let range = at..at + len as u64;
            let appended = match entry {
                InstrumentEntry::Continue => score.append(range, offset as u32, events, limit),
                _ => score.append_chased(range, offset as u32, events, limit),
            };
            if !appended {
                break;
            }
            offset += len;
            entry = InstrumentEntry::Wrap;
        }
        if offset != self.len {
            self.instrument_events.truncate(start);
            self.instrument_overflow[slot / 64] |= 1 << (slot % 64);
        } else if needs_recovery {
            self.fill_recovery(slot, score);
        }
    }
}

pub(crate) struct LayoutChange {
    pub from: u64,
    pub expected: u64,
    pub primed_at: Option<u64>,
    pub slots: [u8; MAX_TRACKS],
}

impl LayoutChange {
    fn new(
        before: &Coefficients,
        after: &Coefficients,
        expected: u64,
        primed_at: Option<u64>,
    ) -> Self {
        let mut slots = [u8::MAX; MAX_TRACKS];
        for (ix, id) in after.layout.tracks.iter().enumerate() {
            if let Some(old_ix) = before.layout.tracks.iter().position(|old| old == id) {
                slots[ix] = old_ix as u8;
            }
        }
        Self {
            from: before.layout.id,
            expected,
            primed_at,
            slots,
        }
    }
}

pub(crate) struct DiskPipe {
    ready: Producer<Box<Page>>,
    recycle: Consumer<Box<Page>>,
    free: VecDeque<Box<Page>>,
    held: Option<Box<Page>>,
}

impl DiskPipe {
    fn preroll(&self, signals: &Signals, epoch: u64, produced: usize, at_end: bool) {
        // Only count once consumption is gated; the callback may have just starved.
        if matches!(signals.state(), (current, Gate::Waiting | Gate::Starved) if current == epoch) {
            let ready = (PAGE_COUNT - self.ready.slots()).min(produced);
            if ready >= PREROLL || (ready != 0 && at_end) {
                signals.open(epoch);
            }
        }
    }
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

#[derive(Default)]
struct Track {
    clips: Vec<Clip>,
    /// Disjoint and sorted by start.
    segments: Vec<Segment>,
    voices: Vec<Voice>,
}

struct Segment {
    output: Range<u64>,
    voices: Range<usize>,
}

struct Clip {
    output: Range<u64>,
    source: PreparedSource,
    slot: usize,
}

enum PreparedSource {
    Wav(Wav),
    Piano(Box<PreparedScore>),
    /// A MIDI clip with nothing to sound.
    Silent,
}

struct Wav {
    pcm: Pcm,
    fade_in_end: u64,
    fade_out_start: u64,
}

#[derive(Clone, Copy)]
struct Pcm {
    // Song frame at source frame zero; a clip may start from inside its WAV.
    origin: i128,
    duration: u64,
    media: MediaKey,
    mono: bool,
}

pub(crate) struct Prepared {
    tracks: Vec<Track>,
    instruments: Vec<Option<InstrumentScore>>,
    piano: Option<Piano>,
    pub end: u64,
    pub rate_hz: u32,
    pub controls: Arc<Coefficients>,
}

impl Prepared {
    pub fn end_frame(tracks: &[TrackPlan], rate_hz: u32) -> u64 {
        tracks
            .iter()
            .flat_map(|track| &track.clips)
            .map(|clip| frame_at(clip.range_ticks.end, rate_hz))
            .max()
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn new(tracks: &[TrackPlan], rate_hz: u32, controls: Arc<Coefficients>) -> Self {
        Self::prepare(tracks, rate_hz, controls, || true).expect("this preparation cannot cancel")
    }

    pub fn prepare(
        tracks: &[TrackPlan],
        rate_hz: u32,
        controls: Arc<Coefficients>,
        wanted: impl Fn() -> bool,
    ) -> Option<Self> {
        let mut slot = 0;
        let mut piano = None;
        let mut prepared = Vec::with_capacity(tracks.len());
        let mut instruments = Vec::new();
        for (track_slot, track) in tracks.iter().enumerate() {
            if controls.is_plugin_instrument(track_slot) {
                if instruments.is_empty() {
                    instruments.resize_with(tracks.len(), || None);
                }
                instruments[track_slot] =
                    Some(InstrumentScore::prepare(&track.clips, rate_hz, &wanted)?);
                slot += track.clips.len();
                prepared.push(Track::default());
                continue;
            }
            let mut clips = Vec::with_capacity(track.clips.len());
            for clip in &track.clips {
                if !wanted() {
                    return None;
                }
                let clip_slot = slot;
                slot += 1;
                let start = frame_at(clip.range_ticks.start, rate_hz);
                let end = frame_at(clip.range_ticks.end, rate_hz);
                let source = match &clip.source {
                    ClipSource::Wav {
                        media,
                        channels,
                        source_start_ticks,
                        source_duration_ticks,
                        virtual_pcm,
                    } => {
                        // Adjacent slices round the same source origin, so their
                        // boundary selects the same source frame on either side.
                        let origin_ticks =
                            i128::from(clip.range_ticks.start) - i128::from(*source_start_ticks);
                        let origin = signed_frame_at(origin_ticks, rate_hz);
                        // Virtual PCM ends on the rounded song frame of its end, so
                        // its length is the difference of the two absolute frames.
                        let duration = if *virtual_pcm {
                            let end = origin_ticks + i128::from(*source_duration_ticks);
                            (signed_frame_at(end, rate_hz) - origin) as u64
                        } else {
                            frame_at(*source_duration_ticks, rate_hz)
                        };
                        PreparedSource::Wav(Wav {
                            pcm: Pcm {
                                origin,
                                duration,
                                media: *media,
                                mono: *channels == SourceChannels::Mono,
                            },
                            fade_in_end: if clip.fades.in_ticks == 0 {
                                start
                            } else {
                                frame_at(clip.range_ticks.start + clip.fades.in_ticks, rate_hz)
                            },
                            fade_out_start: if clip.fades.out_ticks == 0 {
                                end
                            } else {
                                frame_at(clip.range_ticks.end - clip.fades.out_ticks, rate_hz)
                            },
                        })
                    }
                    ClipSource::Midi(score) if start == end || score.phrase.notes().is_empty() => {
                        PreparedSource::Silent
                    }
                    ClipSource::Midi(score) => {
                        let piano = piano.get_or_insert_with(|| {
                            Piano::new(
                                NonZeroU32::new(rate_hz).expect("the output rate is positive"),
                            )
                        });
                        PreparedSource::Piano(Box::new(PreparedScore::prepare(
                            score, piano, rate_hz, end, &wanted,
                        )?))
                    }
                };
                clips.push(Clip {
                    output: start..end,
                    source,
                    slot: clip_slot,
                });
            }
            let (mut segments, mut voices) = (Vec::new(), Vec::new());
            audible_spans(
                track,
                |tick| frame_at(tick, rate_hz),
                |output, heard| {
                    let first = voices.len();
                    voices.extend(heard.iter().copied().filter(|voice| {
                        !matches!(clips[voice.clip].source, PreparedSource::Silent)
                    }));
                    if voices.len() != first {
                        segments.push(Segment {
                            output,
                            voices: first..voices.len(),
                        });
                    }
                },
            );
            prepared.push(Track {
                clips,
                segments,
                voices,
            });
        }
        Some(Self {
            tracks: prepared,
            instruments,
            piano,
            end: Self::end_frame(tracks, rate_hz),
            rate_hz,
            controls,
        })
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
    pub routing: Option<crate::render::EffectGraphs>,
}

struct InstrumentChase {
    entry: Vec<SourceEvent>,
    // If the entry frame and loop start coincide, they share a snapshot.
    looping: Option<Vec<SourceEvent>>,
}

#[derive(Clone, Copy)]
enum InstrumentEntry {
    First,
    Replace,
    Continue,
    Wrap,
}

struct Cursor {
    request: ReadRequest,
    at: u64,
    at_end: bool,
    produced: usize,
    consumed: u64,
    instrument_entry: InstrumentEntry,
    chase: Vec<Option<InstrumentChase>>,
    prepare_recovery: bool,
    indices: [usize; MAX_TRACKS],
    scanned_until: [u64; MAX_TRACKS],
}

impl Cursor {
    fn new(request: ReadRequest) -> Self {
        let at = request.at;
        let mut indices = [0; MAX_TRACKS];
        for (index, track) in indices.iter_mut().zip(&request.plan.tracks) {
            *index = track
                .segments
                .partition_point(|segment| segment.output.end <= at);
        }
        let loop_start = request
            .loop_range
            .as_ref()
            .filter(|range| at < range.end && at != range.start)
            .map(|range| range.start);
        let chase = request
            .plan
            .instruments
            .iter()
            .map(|score| {
                score.as_ref().map(|score| InstrumentChase {
                    entry: score.chase(at),
                    looping: loop_start.map(|start| score.chase(start)),
                })
            })
            .collect();
        Self {
            request,
            at,
            at_end: false,
            produced: 0,
            consumed: 0,
            instrument_entry: InstrumentEntry::First,
            chase,
            prepare_recovery: true,
            indices,
            scanned_until: [at; MAX_TRACKS],
        }
    }

    fn fill(
        &mut self,
        page: &mut Page,
        cache: &mut Cache,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), ReadFailure> {
        self.fill_limit(page, cache, cancelled, PAGE_FRAMES)
    }

    fn audible_at(&self) -> u64 {
        let delay = match self.request.end {
            ReadEnd::Until(end) => end.saturating_sub(self.request.plan.end),
            _ => 0,
        };
        let at = self.request.at + self.consumed.saturating_sub(delay);
        if let Some(range) = &self.request.loop_range
            && self.request.at < range.end
            && at >= range.end
        {
            return range.start + (at - range.start) % (range.end - range.start);
        }
        at
    }

    fn fill_candidate(
        &mut self,
        page: &mut Page,
        cache: &mut Cache,
        signals: &Signals,
        prime: bool,
    ) -> Result<(), ReadFailure> {
        let epoch = self.request.epoch;
        let generation = self.request.plan.controls.layout.id;
        let cancelled =
            || !signals.can_read(epoch) || signals.arrangement.load(Acquire) != generation;
        // Advance the new graph's delay lines before publishing its first audible page.
        // The callback must not repeat the guide while the new instrument starts.
        if prime && let Some(mut graphs) = self.request.routing.take() {
            let mut remaining = graphs.latency();
            while remaining != 0 {
                if cancelled() {
                    return Err(ReadFailure::Superseded);
                }
                self.fill_limit(
                    page,
                    cache,
                    &cancelled,
                    remaining.min(PAGE_FRAMES as u64) as usize,
                )?;
                if page.len == 0 {
                    break;
                }
                if !graphs.prime(page, self.request.plan.rate_hz, || !cancelled()) {
                    self.request.routing = Some(graphs);
                    return Err(ReadFailure::Superseded);
                }
                remaining -= page.len as u64;
            }
            self.request.routing = Some(graphs);
        }
        self.fill(page, cache, &cancelled)
    }

    fn fill_limit(
        &mut self,
        page: &mut Page,
        cache: &mut Cache,
        cancelled: &dyn Fn() -> bool,
        max_frames: usize,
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
            (
                tail.min(max_frames),
                length.min(max_frames).saturating_sub(tail),
                max_frames,
            )
        } else {
            let length = (limit.saturating_sub(self.at)).min(max_frames as u64) as usize;
            (length, 0, length)
        };
        page.epoch = req.epoch;
        page.audition = false;
        page.first = self.at;
        page.len = len;
        page.song_end = req.plan.end;
        page.transport_loop.clone_from(&req.loop_range);
        page.controls = Some(Arc::clone(&req.plan.controls));
        page.retired_controls = None;
        page.routing = None;
        page.retired_routing = None;
        page.layout_change = None;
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
        page.eof = looping.is_none() && page.next >= end;
        page.samples
            .resize(req.plan.tracks.len() * PAGE_FRAMES, [0.0; 2]);
        page.samples.fill([0.0; 2]);
        page.spans.clear();
        page.auxiliary_samples.clear();
        page.auxiliary.clear();
        page.clear_instruments();
        cache.checked.clear();
        let track_count = req.plan.tracks.len();
        for track in 0..track_count {
            page.span_starts[track] = page.spans.len();
            page.instrument_starts[track] = page.instrument_events.len();
            page.recovery_starts[track] = page.recovery_events.len();
            if let Some(Some(score)) = req.plan.instruments.get(track) {
                if cancelled() {
                    return Err(ReadFailure::Superseded);
                }
                let chase = self.chase[track]
                    .as_ref()
                    .expect("prepared instrument chase");
                page.fill_instrument(
                    track,
                    score,
                    chase,
                    self.instrument_entry,
                    self.prepare_recovery,
                );
                continue;
            }
            let samples = &mut page.samples[track * PAGE_FRAMES..][..PAGE_FRAMES];
            let mut read = TrackPage {
                track: &req.plan.tracks[track],
                piano: req.plan.piano.as_ref(),
                samples,
                spans: &mut page.spans,
                auxiliary_samples: &mut page.auxiliary_samples,
                auxiliary: &mut page.auxiliary,
                index: &mut self.indices[track],
                scanned_until: &mut self.scanned_until[track],
                cache,
                opener: req.opener.as_ref(),
                cancelled,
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
                    && span.auxiliary.1 == 0
                {
                    span.end = len;
                } else if !entries.is_empty() {
                    let mut offset = period;
                    while offset < len {
                        for i in entries.clone() {
                            let span = read.spans[i];
                            if span.start + offset < len {
                                // The span's compact auxiliary range belongs to this
                                // period and can be read again without copying PCM.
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
        page.instrument_starts[track_count..].fill(page.instrument_events.len());
        page.recovery_starts[track_count..].fill(page.recovery_events.len());
        // A wrap at the page boundary needs chasing on the next page, even for a
        // one-frame loop whose first and last positions are identical.
        self.instrument_entry = if len != 0 && page.position(len - 1) + 1 != page.next {
            InstrumentEntry::Wrap
        } else {
            InstrumentEntry::Continue
        };
        page.routing = self.request.routing.take();
        self.consumed += len as u64;
        self.at = page.next;
        self.at_end = page.eof;
        Ok(())
    }
}

struct TrackPage<'a> {
    track: &'a Track,
    piano: Option<&'a Piano>,
    samples: &'a mut [[f32; 2]],
    spans: &'a mut Vec<Span>,
    auxiliary_samples: &'a mut Vec<[f32; 2]>,
    auxiliary: &'a mut Vec<Auxiliary>,
    index: &'a mut usize,
    scanned_until: &'a mut u64,
    cache: &'a mut Cache,
    opener: &'a dyn SourceOpener,
    cancelled: &'a dyn Fn() -> bool,
    rate_hz: u32,
}

impl TrackPage<'_> {
    fn fill(&mut self, first: u64, offset: usize, len: usize) -> Result<(), ReadFailure> {
        if len == 0 {
            return Ok(());
        }
        let track = self.track;
        if first < *self.scanned_until {
            *self.index = track
                .segments
                .partition_point(|segment| segment.output.end <= first);
        }
        let end = first + len as u64;
        *self.scanned_until = end;
        while let Some(segment) = track.segments.get(*self.index) {
            if segment.output.start >= end {
                break;
            }
            let a = segment.output.start.max(first);
            let b = segment.output.end.min(end);
            if a < b {
                let start = offset + (a - first) as usize;
                self.fill_span(a..b, start, &track.voices[segment.voices.clone()])?;
            }
            if segment.output.end > end {
                break;
            }
            *self.index += 1;
        }
        Ok(())
    }

    /// The first voice fills the track's own samples; each further one is auxiliary.
    fn fill_span(
        &mut self,
        range: Range<u64>,
        start: usize,
        voices: &[Voice],
    ) -> Result<(), ReadFailure> {
        let track = self.track;
        let len = (range.end - range.start) as usize;
        let first_auxiliary = self.auxiliary.len();
        for (ix, voice) in voices.iter().enumerate() {
            let clip = &track.clips[voice.clip];
            let offset = (ix != 0).then(|| self.push_auxiliary(len, clip));
            let samples = match offset {
                Some(offset) => &mut self.auxiliary_samples[offset..][..len],
                None => &mut self.samples[start..][..len],
            };
            match &clip.source {
                PreparedSource::Wav(wav) => {
                    self.cache.read(
                        self.opener,
                        wav.pcm,
                        self.rate_hz,
                        range.start,
                        samples,
                        self.cancelled,
                    )?;
                    let Some(blend) = voice.blend else {
                        fade(samples, &clip.output, wav, range.clone());
                        continue;
                    };
                    crossfade(samples, blend, blend.left, range.start);
                    let peer = &track.clips[blend.peer];
                    let PreparedSource::Wav(source) = &peer.source else {
                        unreachable!("crossfade peer is WAV")
                    };
                    let offset = self.push_auxiliary(len, peer);
                    let samples = &mut self.auxiliary_samples[offset..];
                    self.cache.read(
                        self.opener,
                        source.pcm,
                        self.rate_hz,
                        range.start,
                        samples,
                        self.cancelled,
                    )?;
                    crossfade(samples, blend, !blend.left, range.start);
                }
                PreparedSource::Piano(score) => {
                    self.cache.mono.clear();
                    self.cache.mono.resize(len, 0.0);
                    score.render(
                        self.piano.expect("a prepared score has a piano"),
                        range.start,
                        &mut self.cache.mono,
                    );
                    for (stereo, &value) in samples.iter_mut().zip(&self.cache.mono) {
                        *stereo = [value; 2];
                    }
                }
                PreparedSource::Silent => unreachable!("silent clips are not voices"),
            }
        }
        let main = &track.clips[voices[0].clip];
        self.spans.push(Span {
            start,
            end: start + len,
            clip_slot: main.slot,
            mono: main.source.is_mono(),
            auxiliary: (first_auxiliary, self.auxiliary.len() - first_auxiliary),
        });
        Ok(())
    }

    /// Returns the offset of the new voice's zeroed samples.
    fn push_auxiliary(&mut self, len: usize, clip: &Clip) -> usize {
        let offset = self.auxiliary_samples.len();
        self.auxiliary_samples.resize(offset + len, [0.; 2]);
        self.auxiliary.push(Auxiliary {
            offset,
            clip_slot: clip.slot,
            mono: clip.source.is_mono(),
        });
        offset
    }
}

impl PreparedSource {
    fn is_mono(&self) -> bool {
        match self {
            Self::Wav(wav) => wav.pcm.mono,
            Self::Piano(_) | Self::Silent => true,
        }
    }
}

/// Applies the clip's own linear fades.
fn fade(samples: &mut [[f32; 2]], output: &Range<u64>, wav: &Wav, range: Range<u64>) {
    let in_end = range.end.min(wav.fade_in_end);
    for (sample, frame) in samples.iter_mut().zip(range.start..in_end) {
        scale(
            sample,
            linear_fade(frame - output.start, wav.fade_in_end - output.start),
        );
    }
    let out_start = range.start.max(wav.fade_out_start).min(range.end);
    for (sample, frame) in samples[(out_start - range.start) as usize..]
        .iter_mut()
        .zip(out_start..range.end)
    {
        scale(
            sample,
            linear_fade(output.end - 1 - frame, output.end - wav.fade_out_start),
        );
    }
}

fn crossfade(samples: &mut [[f32; 2]], blend: Blend, outgoing: bool, first: u64) {
    let frames = blend.end - blend.first;
    for (sample, frame) in samples.iter_mut().zip(first..) {
        let (left, right) = equal_power(frame - blend.first, frames);
        scale(sample, if outgoing { left } else { right });
    }
}

fn scale(sample: &mut [f32; 2], gain: f32) {
    sample[0] *= gain;
    sample[1] *= gain;
}

fn linear_fade(frame: u64, frames: u64) -> f32 {
    if frames == 1 {
        0.
    } else {
        (frame as f64 / (frames - 1) as f64) as f32
    }
}

fn equal_power(frame: u64, frames: u64) -> (f32, f32) {
    if frames == 1 {
        let center = std::f32::consts::FRAC_1_SQRT_2;
        (center, center)
    } else if frame == 0 {
        (1., 0.)
    } else if frame == frames - 1 {
        (0., 1.)
    } else {
        let (right, left) =
            (std::f64::consts::FRAC_PI_2 * frame as f64 / (frames - 1) as f64).sin_cos();
        (left as f32, right as f32)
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
    mono: Vec<f32>,
}

impl Cache {
    fn new() -> Self {
        Self {
            checked: HashSet::new(),
            readers: Lru::new(READER_LIMIT),
            pages: Lru::new(CACHE_PAGES),
            origin: None,
            mono: Vec::new(),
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
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), ReadFailure> {
        if cancelled() {
            return Err(ReadFailure::Superseded);
        }
        if self.checked.insert(media) {
            opener
                .validate(media)
                .map_err(|error| read_failure(media, error))?;
        }
        Ok(())
    }

    /// Fills `out` from the song frame `first`, leaving zeros past the source's end.
    fn read(
        &mut self,
        opener: &dyn SourceOpener,
        pcm: Pcm,
        rate_hz: u32,
        first: u64,
        out: &mut [[f32; 2]],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), ReadFailure> {
        self.check(opener, pcm.media, cancelled)?;
        let source_at = (i128::from(first) - pcm.origin) as u64;
        let valid = (out.len() as u64).min(pcm.duration.saturating_sub(source_at)) as usize;
        self.copy(
            opener,
            ReaderKey(pcm.media, rate_hz),
            source_at..pcm.duration,
            &mut out[..valid],
            cancelled,
        )
    }

    fn copy(
        &mut self,
        opener: &dyn SourceOpener,
        reader_key: ReaderKey,
        source: Range<u64>,
        mut out: &mut [[f32; 2]],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), ReadFailure> {
        let ReaderKey(media, rate_hz) = reader_key;
        let mut at = source.start;
        while !out.is_empty() {
            if cancelled() {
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
                    .read_cancellable(first, &mut frames[..capacity], cancelled)
                    .map_err(|error| read_failure(media, error))?
                    .ok_or(ReadFailure::Superseded)?;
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
    audition: Option<AuditionRead>,
    reserved: Option<ReadRequest>,
    signals: Arc<Signals>,
}

impl DiskPump {
    pub fn new(signals: Arc<Signals>) -> Self {
        Self {
            cache: Cache::new(),
            pipe: None,
            cursor: None,
            audition: None,
            reserved: None,
            signals,
        }
    }

    pub fn set_pipe(&mut self, pipe: Option<DiskPipe>) {
        self.pipe = pipe;
        self.set_request(None);
    }

    pub fn set_request(&mut self, request: Option<ReadRequest>) {
        if let Some(pipe) = &mut self.pipe
            && let Some(page) = pipe.held.take()
        {
            pipe.free.push_back(page);
        }
        self.cursor = request.map(Cursor::new);
        self.reserved = None;
        self.audition = None;
    }

    pub fn set_audition(&mut self, audition: AuditionRead) {
        self.set_request(None);
        self.audition = Some(audition);
    }

    pub fn reserve(&mut self, request: ReadRequest) {
        if self
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.request.epoch == request.epoch)
            && self.signals.arrangement.load(Acquire) == request.plan.controls.layout.id
        {
            self.reserved = Some(request);
        }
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
        self.audition.is_some()
            || self
                .cursor
                .as_ref()
                .is_some_and(|cursor| self.signals.can_read(cursor.request.epoch))
    }

    pub fn pump(&mut self) -> Result<bool, (u64, String)> {
        let Some(pipe) = &mut self.pipe else {
            return Ok(false);
        };
        while let Ok(mut page) = pipe.recycle.pop() {
            page.clear_instruments();
            page.retired_controls = None;
            page.retired_routing = None;
            page.routing = None;
            pipe.free.push_back(page);
        }
        if let Some(read) = &mut self.audition {
            let epoch = read.epoch;
            if !self.signals.can_read(epoch) {
                self.audition = None;
                return Ok(false);
            }
            let mut wrote = false;
            if pipe.ready.slots() != 0
                && !read.at_end
                && let Some(mut page) = pipe.free.pop_front()
            {
                page.clear_instruments();
                let result = read.fill(&mut page);
                if result.is_err() || !self.signals.can_read(epoch) {
                    pipe.free.push_back(page);
                    self.audition = None;
                    return result.map(|()| false).map_err(|error| {
                        (epoch, format!("Could not read comparison audio: {error}"))
                    });
                }
                // The callback is the only consumer, so it cannot take the checked slot.
                if let Err(PushError::Full(page)) = pipe.ready.push(page) {
                    pipe.free.push_back(page);
                    unreachable!("ready queue lost the producer's slot");
                }
                read.produced = read.produced.saturating_add(1);
                wrote = true;
            }
            pipe.preroll(&self.signals, epoch, read.produced, read.at_end);
            return Ok(wrote);
        }
        let Some(cursor) = &mut self.cursor else {
            return Ok(false);
        };
        let epoch = cursor.request.epoch;
        if !self.signals.can_read(epoch) {
            self.reserved = None;
            if let Some(page) = pipe.held.take() {
                pipe.free.push_back(page);
            }
            return Ok(false);
        }
        let mut wrote = false;
        if pipe.ready.slots() != 0 {
            // A candidate cannot replace an already published page. When a queue is
            // running low, restore the lead with the old cursor before rendering it.
            if pipe.held.is_none()
                && (cursor.at_end || pipe.ready.slots() <= PAGE_COUNT - PREROLL + 1)
                && !pipe.free.is_empty()
                && let Some(mut request) = self.reserved.take()
            {
                let generation = request.plan.controls.layout.id;
                if self.signals.arrangement.load(Acquire) == generation {
                    // Adding or removing lookahead changes the distance from the
                    // read head to the audible frame, even on audio-only tracks.
                    let prime = request.routing.is_some()
                        && (!request.plan.instruments.is_empty()
                            || !cursor.request.plan.instruments.is_empty()
                            || request.plan.controls.has_built_ins
                            || cursor.request.plan.controls.has_built_ins);
                    let primed_at = prime.then(|| cursor.audible_at());
                    request.at = primed_at.unwrap_or(cursor.at);
                    let mut candidate = Cursor::new(request);
                    // Clip-only edits can reuse the graph and its currently held Score notes.
                    candidate.instrument_entry = InstrumentEntry::Replace;
                    let mut page = pipe.free.pop_front().expect("the pool has a free page");
                    match candidate.fill_candidate(&mut page, &mut self.cache, &self.signals, prime)
                    {
                        Ok(())
                            if self.signals.can_read(epoch)
                                && self.signals.arrangement.load(Acquire) == generation =>
                        {
                            page.layout_change = Some(LayoutChange::new(
                                &cursor.request.plan.controls,
                                &candidate.request.plan.controls,
                                cursor.at,
                                primed_at,
                            ));
                            // It is SPSC: the checked slot can't disappear while filling.
                            match pipe.ready.push(page) {
                                Ok(()) => {
                                    candidate.produced = cursor.produced + 1;
                                    *cursor = candidate;
                                    wrote = true;
                                }
                                Err(PushError::Full(page)) => {
                                    pipe.free.push_back(page);
                                    unreachable!("ready queue lost the producer's slot");
                                }
                            }
                        }
                        Ok(()) | Err(ReadFailure::Superseded) => pipe.free.push_back(page),
                        Err(ReadFailure::Media(media, error)) => {
                            self.cache.invalidate(media);
                            pipe.free.push_back(page);
                            if self.signals.arrangement.load(Acquire) == generation {
                                return Err((epoch, error));
                            }
                        }
                    }
                }
            }
        }
        if !wrote && pipe.ready.slots() != 0 {
            let page = if let Some(page) = pipe.held.take() {
                Some(page)
            } else if !cursor.at_end
                && let Some(mut page) = pipe.free.pop_front()
            {
                let signals = &self.signals;
                match cursor.fill(&mut page, &mut self.cache, &|| !signals.can_read(epoch)) {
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
        pipe.preroll(
            &self.signals,
            epoch,
            cursor.produced,
            cursor.at_end && pipe.held.is_none(),
        );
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
    page: Box<Page>,
}

impl PageReader {
    pub fn range(plan: Arc<Prepared>, opener: Arc<dyn SourceOpener>, frames: Range<u64>) -> Self {
        let mut cursor = Cursor::new(ReadRequest {
            epoch: 1,
            end: ReadEnd::Until(frames.end),
            routing: None,
            plan,
            opener,
            at: frames.start,
            loop_range: None,
            repeat_short: false,
        });
        cursor.prepare_recovery = false;
        Self {
            cursor,
            cache: Cache::new(),
            page: Box::new(Page::new()),
        }
    }

    /// Returns `None` once the cursor reaches the end of the requested range or song.
    pub fn next_page(&mut self, cancelled: &dyn Fn() -> bool) -> Result<Option<&Page>, RangeError> {
        let ReadEnd::Until(end) = self.cursor.request.end else {
            unreachable!()
        };
        if self.cursor.at >= end {
            return Ok(None);
        }
        match self.cursor.fill(&mut self.page, &mut self.cache, cancelled) {
            Ok(()) => Ok(Some(&self.page)),
            Err(ReadFailure::Media(_, message)) => Err(RangeError::Media(message)),
            Err(ReadFailure::Superseded) => Err(RangeError::Cancelled),
        }
    }
}

pub(crate) fn is_prereading(gate: Gate) -> bool {
    matches!(gate, Gate::Waiting | Gate::Running | Gate::Starved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipPlan, MixState, SourceError, TICKS_PER_SECOND, TrackMix, project::SessionMix};
    use foil_project::session::{
        Command, Session,
        midi::{CcInput, MidiClipInput, MidiEdit, NoteInput},
        routing::{AuKey, PluginKey, PluginState},
    };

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

    const RATE: u32 = 48_000;

    fn instrument_plan(clips: impl IntoIterator<Item = MidiClipInput>) -> Arc<Prepared> {
        let mut session = Session::empty();
        let unit = PluginState::new(
            PluginKey::AudioUnit {
                component: AuKey::new(u32::from_be_bytes(*b"aumu"), 1, 1),
                version: 1,
            },
            "Instrument",
            Arc::from([]),
        );
        for clip in clips {
            session
                .execute(Command::Midi(MidiEdit::new_plugin_track(
                    &session,
                    unit.clone(),
                    clip,
                )))
                .unwrap();
        }
        let (_, plan, _) = SessionMix::prepare(&session).unwrap();
        Arc::new(Prepared::new(
            &plan.tracks,
            RATE,
            Arc::new(Coefficients::new(&plan.mix, RATE)),
        ))
    }

    fn instrument_request(
        plan: Arc<Prepared>,
        at: u64,
        loop_range: Option<Range<u64>>,
    ) -> ReadRequest {
        ReadRequest {
            epoch: 1,
            end: ReadEnd::Song,
            routing: None,
            plan,
            opener: Arc::new(Silence),
            at,
            repeat_short: loop_range.is_some(),
            loop_range,
        }
    }

    fn event_bytes(events: &[SourceEvent]) -> Vec<(u32, Option<[u8; 3]>)> {
        events
            .iter()
            .map(|event| {
                assert!(matches!(event.source, EventLayer::Score));
                let message = match event.event {
                    EventKind::Message(message) => Some(message.bytes()),
                    EventKind::Release => None,
                };
                (event.offset, message)
            })
            .collect()
    }

    #[test]
    fn au_instrument_score_pages_chase_seek_but_not_ordinary_page_boundaries() {
        let prepared = instrument_plan([MidiClipInput::new(
            "Held and sustained",
            0,
            400,
            vec![
                NoteInput::new(0, 60, 0, 60, 100),
                NoteInput::new(0, 61, 0, 12, 101),
                NoteInput::new(0, 62, 40, 80, 102),
                NoteInput::new(1, 65, 1, 39, 91),
                NoteInput::new(1, 65, 2, 58, 92),
            ],
            vec![
                CcInput::new(0, 64, 5, 127),
                CcInput::new(0, 74, 19, 37),
                CcInput::new(0, 1, 130, 94),
            ],
        )]);
        let mut reader = PageReader::range(Arc::clone(&prepared), Arc::new(Silence), 1000..4000);
        let first = reader.next_page(&|| false).unwrap().unwrap();
        assert!(
            first.spans.is_empty(),
            "the AU track must not render piano PCM"
        );
        let events = event_bytes(first.instrument_events(0).unwrap());
        let at_start = |message| {
            events
                .iter()
                .position(|event| *event == (0, Some(message)))
                .unwrap()
        };
        let pedal = at_start([0xb0, 64, 127]);
        let sustained_on = at_start([0x90, 61, 101]);
        let sustained_off = at_start([0x80, 61, 0]);
        let starting = at_start([0x90, 62, 102]);
        assert!(pedal < sustained_on && sustained_on < sustained_off && sustained_off < starting);
        assert_eq!(
            events
                .iter()
                .filter(|event| **event == events[starting])
                .count(),
            1
        );
        assert!(events.contains(&(0, Some([0x90, 60, 100]))));
        assert!(events.contains(&(0, Some([0xb0, 74, 37]))));
        assert!(events.contains(&(500, Some([0x80, 60, 0]))));
        assert!(events.contains(&(0, Some([0x91, 65, 92]))));
        assert!(!events.contains(&(0, Some([0x81, 65, 0]))));
        assert!(events.contains(&(500, Some([0x81, 65, 0]))));
        let second = reader.next_page(&|| false).unwrap().unwrap();
        assert_eq!(second.first, 3048);
        assert_eq!(
            event_bytes(second.instrument_events(0).unwrap()),
            [(202, Some([0xb0, 1, 94]))]
        );
        assert!(second.instrument_recovery(0).unwrap().is_empty());

        let mut initial = instrument_request(Arc::clone(&prepared), 0, None);
        initial.end = ReadEnd::Until(1000);
        let signals = Arc::new(Signals::default());
        let mut disk = DiskPump::new(Arc::clone(&signals));
        let (pipe, mut render) = pipes();
        disk.set_pipe(Some(pipe));
        disk.set_request(Some(initial));
        signals.request(1, Gate::Waiting);
        assert!(disk.pump().unwrap());
        assert_eq!(render.ready.pop().unwrap().next, 1000);
        disk.reserve(instrument_request(prepared, 0, None));
        assert!(disk.pump().unwrap());
        let candidate = render.ready.pop().unwrap();
        assert_eq!(candidate.first, 1000);
        let replacement = event_bytes(candidate.instrument_events(0).unwrap());
        assert_eq!(replacement[0], (0, None));
        assert_eq!(&replacement[1..], events.as_slice());
    }

    #[test]
    fn au_instrument_score_short_loop_chases_each_wrap_at_its_page_offset() {
        let prepared = instrument_plan([MidiClipInput::new(
            "Loop",
            0,
            80,
            vec![
                NoteInput::new(0, 60, 0, 20, 100),
                NoteInput::new(0, 62, 4, 4, 102),
            ],
            vec![CcInput::new(0, 74, 2, 37)],
        )]);
        let mut page = Page::new();
        let mut cache = Cache::new();
        let mut cursor = Cursor::new(instrument_request(Arc::clone(&prepared), 0, Some(100..300)));
        assert!(cursor.fill(&mut page, &mut cache, &|| false).is_ok());
        assert_eq!((page.first, page.len, page.next), (0, 300, 100));
        assert_eq!(
            event_bytes(page.instrument_events(0).unwrap()),
            [
                (0, Some([0x90, 60, 100])),
                (50, Some([0xb0, 74, 37])),
                (100, Some([0x90, 62, 102])),
                (200, Some([0x80, 62, 0])),
            ]
        );

        assert!(cursor.fill(&mut page, &mut cache, &|| false).is_ok());
        assert_eq!((page.first, page.len, page.next), (100, PAGE_FRAMES, 148));
        assert!(page.instrument_recovery(0).unwrap().is_empty());
        let events = event_bytes(page.instrument_events(0).unwrap());
        let mut events = events.as_slice();
        for offset in (0..PAGE_FRAMES as u32).step_by(200) {
            assert_eq!(page.position(offset as usize), 100);
            let count = events.partition_point(|event| event.0 == offset);
            assert_eq!(
                &events[..count],
                [
                    (offset, None),
                    (offset, Some([0xb0, 74, 37])),
                    (offset, Some([0x90, 60, 100])),
                    (offset, Some([0x90, 62, 102])),
                ]
            );
            events = &events[count..];
            if offset + 100 < PAGE_FRAMES as u32 {
                assert_eq!(events[0], (offset + 100, Some([0x80, 62, 0])));
                events = &events[1..];
            }
        }
        assert!(events.is_empty());

        assert!(cursor.fill(&mut page, &mut cache, &|| false).is_ok());
        let events = event_bytes(page.instrument_events(0).unwrap());
        assert_eq!(events[0], (52, Some([0x80, 62, 0])));
        assert_eq!(events[1], (152, None));
        assert_eq!(
            event_bytes(page.instrument_recovery(0).unwrap()),
            [
                (0, None),
                (0, Some([0xb0, 74, 37])),
                (0, Some([0x90, 60, 100])),
                (0, Some([0x90, 62, 102])),
            ]
        );

        let mut exact = Cursor::new(instrument_request(prepared, 100, Some(100..356)));
        assert!(exact.fill(&mut page, &mut cache, &|| false).is_ok());
        assert_eq!(page.next, 100);
        assert_eq!(
            event_bytes(page.instrument_events(0).unwrap())[0],
            (0, Some([0xb0, 74, 37]))
        );
        assert!(exact.fill(&mut page, &mut cache, &|| false).is_ok());
        assert_eq!(
            event_bytes(page.instrument_events(0).unwrap())[0],
            (0, None)
        );
    }

    #[test]
    fn au_instrument_score_page_overflow_is_per_slot_and_cleared_on_reuse() {
        let controls = |name, count: u8| {
            MidiClipInput::new(
                name,
                0,
                100,
                vec![],
                (20..20 + count)
                    .map(|cc| CcInput::new(0, cc, 0, 90))
                    .collect(),
            )
        };
        let prepared = instrument_plan([controls("Too dense", 16), controls("At limit", 15)]);
        let mut cursor = Cursor::new(instrument_request(Arc::clone(&prepared), 1, Some(1..2)));
        let mut page = Page::new();
        let mut cache = Cache::new();
        assert!(cursor.fill(&mut page, &mut cache, &|| false).is_ok());
        assert!(page.instrument_events(0).is_none());
        let first = page.instrument_events(1).unwrap();
        assert_eq!(first.len(), MAX_INSTRUMENT_PAGE_EVENTS - 1);
        assert_eq!(event_bytes(&first[..1]), [(0, Some([0xb0, 20, 90]))]);

        assert!(cursor.fill(&mut page, &mut cache, &|| false).is_ok());
        assert!(page.instrument_events(0).is_none());
        let next = page.instrument_events(1).unwrap();
        assert_eq!(next.len(), MAX_INSTRUMENT_PAGE_EVENTS);
        assert_eq!(event_bytes(&next[..1]), [(0, None)]);

        let mut straight = Cursor::new(instrument_request(prepared, 0, None));
        assert!(straight.fill(&mut page, &mut cache, &|| false).is_ok());
        let first = page.instrument_events(0).unwrap();
        assert_eq!(first.len(), 16);
        assert_eq!(event_bytes(&first[..1]), [(0, Some([0xb0, 20, 90]))]);
        let second = page.instrument_events(1).unwrap();
        assert_eq!(second.len(), 15);
        assert_eq!(event_bytes(&second[..1]), [(0, Some([0xb0, 20, 90]))]);
    }

    #[test]
    fn recycling_a_page_does_not_wait_for_retired_effects() {
        use std::{sync::mpsc, time::Duration};

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let (pipe, mut render) = pipes();
        let mut disk = DiskPump::new(Arc::new(Signals::default()));
        disk.set_pipe(Some(pipe));

        let mut page = Box::new(Page::new());
        page.retired_routing = Some(crate::render::EffectGraphs::with_reap_callback(move || {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            finished_tx.send(()).unwrap();
        }));
        assert!(render.recycle.push(page).is_ok());
        assert_eq!(disk.pump(), Ok(false));
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        // Neither the recycle turn nor another disk turn needed the destructor to finish.
        assert_eq!(disk.pump(), Ok(false));
        release_tx.send(()).unwrap();
        finished_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    }

    #[test]
    fn full_track_page_pool_caps_pcm_at_sixteen_mib_and_reuses_buffers() {
        let tracks: Vec<_> = (0..128)
            .map(|id| TrackPlan {
                id,
                kind: crate::TrackKind::Audio,
                play_overlaps: false,
                clips: vec![ClipPlan {
                    id,
                    layer: 0,
                    range_ticks: 0..TICKS_PER_SECOND,
                    fades: crate::FadePlan::default(),
                    source: ClipSource::Wav {
                        media: MediaKey {
                            id: 1,
                            fingerprint: 1,
                        },
                        channels: SourceChannels::Stereo,
                        source_start_ticks: 0,
                        source_duration_ticks: TICKS_PER_SECOND,
                        virtual_pcm: false,
                    },
                }],
            })
            .collect();
        let mix = MixState {
            tracks: vec![TrackMix::default(); tracks.len()],
            clip_gains_db: vec![0.0; tracks.len()],
            ..MixState::default()
        };
        let plan = Prepared::new(&tracks, 48_000, Arc::new(Coefficients::new(&mix, 48_000)));
        let signals = Arc::new(Signals::default());
        let mut disk = DiskPump::new(Arc::clone(&signals));
        let (pipe, mut render) = pipes();
        assert_eq!(pipe.ready.slots(), 8);
        assert_eq!(render.recycle.slots(), 8);
        disk.set_pipe(Some(pipe));
        disk.set_request(Some(ReadRequest {
            epoch: 1,
            end: ReadEnd::Song,
            routing: None,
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

    /// Every frame holds the media ID and the source frame.
    struct Counting;

    impl SourceOpener for Counting {
        fn validate(&self, _: MediaKey) -> Result<(), SourceError> {
            Ok(())
        }

        fn open(&self, media: MediaKey, _: u32) -> Result<Box<dyn SourceReader>, SourceError> {
            Ok(Box::new(CountingReader(media.id as f32)))
        }
    }

    struct CountingReader(f32);

    impl SourceReader for CountingReader {
        fn read_at(&mut self, at: u64, out: &mut [[f32; 2]]) -> Result<usize, SourceError> {
            for (frame, sample) in (at..).zip(out.iter_mut()) {
                *sample = [self.0, frame as f32];
            }
            Ok(out.len())
        }
    }

    #[test]
    fn tempo_map_overlaps_keep_source_offsets_through_a_repeated_short_loop() {
        let frame = TICKS_PER_SECOND / u64::from(RATE);
        let clip = |id, layer, range: Range<u64>| ClipPlan {
            id,
            layer,
            range_ticks: range.start * frame..range.end * frame,
            fades: crate::FadePlan::default(),
            source: ClipSource::Wav {
                media: MediaKey {
                    id,
                    fingerprint: id,
                },
                channels: SourceChannels::Stereo,
                source_start_ticks: 0,
                source_duration_ticks: (range.end - range.start) * frame,
                virtual_pcm: false,
            },
        };
        let prepare = |play_overlaps| {
            let tracks = [TrackPlan {
                id: 1,
                kind: crate::TrackKind::Audio,
                play_overlaps,
                clips: vec![clip(1, 0, 0..300), clip(2, 1, 100..150)],
            }];
            let mix = MixState {
                tracks: vec![TrackMix::default()],
                clip_gains_db: vec![0.0; 2],
                ..MixState::default()
            };
            Arc::new(Prepared::new(
                &tracks,
                RATE,
                Arc::new(Coefficients::new(&mix, RATE)),
            ))
        };
        for play_overlaps in [false, true] {
            let mut request = instrument_request(prepare(play_overlaps), 50, Some(50..250));
            request.opener = Arc::new(Counting);
            let mut cursor = Cursor::new(request);
            let mut page = Page::new();
            assert!(cursor.fill(&mut page, &mut Cache::new(), &|| false).is_ok());
            let mut covered = 0;
            for span in &page.spans {
                assert_eq!(span.start, covered);
                covered = span.end;
                for offset in span.start..span.end {
                    let at = page.position(offset);
                    let under = [1., at as f32];
                    let (main, rest) = if (100..150).contains(&at) {
                        let over = [2., (at - 100) as f32];
                        (over, play_overlaps.then_some(under))
                    } else {
                        (under, None)
                    };
                    assert_eq!(page.samples[offset], main);
                    let (first, count) = span.auxiliary;
                    assert_eq!(count, usize::from(rest.is_some()));
                    if let Some(rest) = rest {
                        let voice = page.auxiliary[first];
                        assert_eq!(voice.clip_slot, 0);
                        assert_eq!(
                            page.auxiliary_samples[voice.offset + offset - span.start],
                            rest
                        );
                    }
                }
            }
            assert_eq!(covered, PAGE_FRAMES);
            // Repeats share the first period's PCM.
            assert_eq!(
                page.auxiliary_samples.len(),
                if play_overlaps { 50 } else { 0 }
            );
        }
    }

    /// Runs `interrupt` in the middle of each read, like a seek during a long tile.
    struct Tiles(Arc<dyn Fn() + Send + Sync>);

    impl SourceOpener for Tiles {
        fn validate(&self, _: MediaKey) -> Result<(), SourceError> {
            Ok(())
        }

        fn open(&self, _: MediaKey, _: u32) -> Result<Box<dyn SourceReader>, SourceError> {
            Ok(Box::new(Self(Arc::clone(&self.0))))
        }
    }

    impl SourceReader for Tiles {
        fn read_at(&mut self, _: u64, out: &mut [[f32; 2]]) -> Result<usize, SourceError> {
            out.fill([0.5; 2]);
            Ok(out.len())
        }

        fn read_cancellable(
            &mut self,
            first: u64,
            out: &mut [[f32; 2]],
            cancelled: &dyn Fn() -> bool,
        ) -> Result<Option<usize>, SourceError> {
            (self.0)();
            if cancelled() {
                return Ok(None);
            }
            self.read_at(first, out).map(Some)
        }
    }

    fn wav_plan(
        start: u64,
        source_start_ticks: u64,
        source_duration_ticks: u64,
        virtual_pcm: bool,
    ) -> Arc<Prepared> {
        let end = start - source_start_ticks + source_duration_ticks;
        let tracks = [TrackPlan {
            id: 1,
            kind: crate::TrackKind::Audio,
            play_overlaps: false,
            clips: vec![ClipPlan {
                id: 1,
                layer: 0,
                range_ticks: start..end,
                fades: crate::FadePlan::default(),
                source: ClipSource::Wav {
                    media: MediaKey {
                        id: 1,
                        fingerprint: 1,
                    },
                    channels: SourceChannels::Stereo,
                    source_start_ticks,
                    source_duration_ticks,
                    virtual_pcm,
                },
            }],
        }];
        let mix = MixState {
            tracks: vec![TrackMix::default()],
            clip_gains_db: vec![0.0],
            ..MixState::default()
        };
        Arc::new(Prepared::new(
            &tracks,
            RATE,
            Arc::new(Coefficients::new(&mix, RATE)),
        ))
    }

    #[test]
    fn tempo_map_a_read_cancelled_inside_a_tile_is_not_a_media_failure() {
        use std::sync::atomic::AtomicBool;

        let prepared = wav_plan(0, 0, TICKS_PER_SECOND, false);
        let signals = Arc::new(Signals::default());
        let seek = Arc::new(AtomicBool::new(true));
        let opener = Arc::new(Tiles(Arc::new({
            let (signals, seek) = (Arc::clone(&signals), Arc::clone(&seek));
            move || {
                if seek.swap(false, Acquire) {
                    signals.request(2, Gate::Waiting);
                }
            }
        })));
        let (pipe, mut render) = pipes();
        let mut disk = DiskPump::new(Arc::clone(&signals));
        disk.set_pipe(Some(pipe));
        let request = |epoch| ReadRequest {
            epoch,
            opener: opener.clone(),
            ..instrument_request(Arc::clone(&prepared), 0, None)
        };
        signals.request(1, Gate::Waiting);
        disk.set_request(Some(request(1)));
        assert_eq!(disk.pump(), Ok(false));
        assert!(render.ready.pop().is_err());

        // The abandoned read must not have been cached as the source's samples.
        disk.set_request(Some(request(2)));
        assert_eq!(disk.pump(), Ok(true));
        assert_eq!(render.ready.pop().unwrap().samples[0], [0.5; 2]);
    }

    #[test]
    fn tempo_map_offline_cancellation_reaches_a_running_read() {
        use std::sync::atomic::{AtomicBool, Ordering::Release};

        let cancel = Arc::new(AtomicBool::new(false));
        let opener = Tiles(Arc::new({
            let cancel = Arc::clone(&cancel);
            move || cancel.store(true, Release)
        }));
        let prepared = wav_plan(0, 0, TICKS_PER_SECOND, false);
        let mut reader = PageReader::range(prepared, Arc::new(opener), 0..PAGE_FRAMES as u64);
        assert!(matches!(
            reader.next_page(&|| cancel.load(Acquire)),
            Err(RangeError::Cancelled)
        ));
    }

    #[test]
    fn tempo_map_virtual_pcm_ends_on_the_rounded_song_frame() {
        // The source starts 0.4 frames into the song and ends 10.8 frames into it.
        let frame = TICKS_PER_SECOND / u64::from(RATE);
        let origin = frame * 2 / 5;
        let prepared = wav_plan(frame, frame - origin, frame * 52 / 5, true);
        let mut reader = PageReader::range(prepared, Arc::new(Counting), 0..11);
        let page = reader.next_page(&|| false).unwrap().unwrap();
        assert_eq!(page.samples[10], [1., 10.]);
    }
}
