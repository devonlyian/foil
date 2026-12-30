use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
};

use async_channel::{Receiver, Sender};
use foil_audio::pcm_format;
use foil_dsp::{
    peaks::{
        Peak, PeakBuilder, PeakCache, PeakKey, PeakTile, TILE_BUCKETS, TileAddress,
        aggregate_range, bucket_frames, level_for_frames_per_pixel,
    },
    wav::{WavError, WavReader},
};
use foil_project::{
    session::{Clip, Material, MediaId, MediaSource, Session, SourceInfo, Take, timing::AudioWarp},
    time::{TICKS_PER_SECOND, TempoMap, Time},
};
use gpui_kit::{
    component::{Disableable, button::Button},
    prelude::*,
    *,
};

use crate::{
    arrange::{FoilApp, button, row},
    messages::{Message, Notice, import as m, notice, project},
    theme::palette,
    timeline::{AxisScale, TimeAxis},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SourceKey {
    origin: u64,
    media: MediaId,
}

type TileKey = PeakKey<SourceKey>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EdgeKey {
    source_id: SourceKey,
    fingerprint: u64,
    first: u64,
    end: u64,
}

struct Source {
    key: SourceKey,
    fingerprint: u64,
    media: MediaSource,
    demand_only: bool,
    #[cfg(test)]
    build_steps: std::sync::atomic::AtomicUsize,
}

impl Source {
    fn tile(&self, address: TileAddress) -> TileKey {
        PeakKey {
            source_id: self.key,
            fingerprint: self.fingerprint,
            address,
        }
    }
}

struct Work {
    version: u64,
    sources: Arc<[Source]>,
    demand: Vec<TileKey>,
    edges: Vec<EdgeKey>,
    buffering: bool,
}

#[derive(Clone)]
struct Failure {
    unavailable: bool,
    detail: Notice,
}

enum Update {
    Tile(u64, TileKey, Arc<PeakTile>),
    Edge(u64, EdgeKey, Peak),
    Failure(u64, MediaId, Failure),
    Warning(Notice),
}

pub(crate) struct Waveforms {
    sources: Arc<[Source]>,
    version: u64,
    sent_version: u64,
    buffering: bool,
    demand: Vec<TileKey>,
    requested: HashSet<TileKey>,
    ready: HashMap<TileKey, Arc<PeakTile>>,
    edges: HashSet<EdgeKey>,
    peaks: HashMap<EdgeKey, Peak>,
    failed: HashMap<MediaId, Failure>,
    warning: Option<Notice>,
    work: Sender<Work>,
    cancelled: Arc<AtomicBool>,
    // Drop the sender before the tasks; no I/O or waiting on the window thread.
    _worker: Task<()>,
    _listener: Task<()>,
}

impl Drop for Waveforms {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.work.close();
    }
}

impl Waveforms {
    pub(crate) fn new(window: &Window, cx: &Context<FoilApp>) -> Self {
        let (work, rx) = async_channel::bounded(1);
        let (updates, incoming) = async_channel::bounded(32);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = cx
            .background_executor()
            .spawn_with_priority(Priority::Low, run(rx, updates, cancelled.clone()));
        let listener = cx.spawn_in(window, async move |view, cx| {
            while let Ok(first) = incoming.recv().await {
                let result = cx.update(|_, cx| {
                    view.update(cx, |app, cx| {
                        if let Some(waves) = &mut app.waveforms {
                            let mut changed = waves.accept(first);
                            while let Ok(update) = incoming.try_recv() {
                                changed |= waves.accept(update);
                            }
                            if changed {
                                cx.notify();
                            }
                        }
                    })
                });
                if !matches!(result, Ok(Ok(()))) {
                    break;
                }
            }
        });
        Self {
            sources: Arc::default(),
            version: 0,
            sent_version: 0,
            buffering: false,
            demand: Vec::new(),
            requested: HashSet::new(),
            ready: HashMap::new(),
            edges: HashSet::new(),
            peaks: HashMap::new(),
            failed: HashMap::new(),
            warning: None,
            work,
            cancelled,
            _worker: worker,
            _listener: listener,
        }
    }

    fn accept(&mut self, update: Update) -> bool {
        match update {
            Update::Warning(warning) => {
                self.warning = Some(warning);
                true
            }
            Update::Failure(version, id, failure) if version == self.version => {
                self.ready.retain(|key, _| key.source_id.media != id);
                self.peaks.retain(|key, _| key.source_id.media != id);
                self.failed.insert(id, failure);
                true
            }
            Update::Edge(version, key, peak)
                if version == self.version
                    && self.edges.contains(&key)
                    && !self.failed.contains_key(&key.source_id.media) =>
            {
                self.peaks.insert(key, peak).is_none()
            }
            Update::Tile(version, key, tile)
                if version == self.version
                    && self.requested.contains(&key)
                    && !self.failed.contains_key(&key.source_id.media) =>
            {
                self.ready.insert(key, tile).is_none()
            }
            _ => false,
        }
    }

    pub(crate) fn warning(&self) -> Option<&Notice> {
        self.warning.as_ref()
    }

    pub(crate) fn reconcile(&mut self, session: &Session) {
        // A run may contain hours of source material across many takes. Build
        // its peaks only for the regions requested by visible surfaces.
        let take_media: HashSet<_> = session.takes().iter().map(|take| take.media()).collect();
        fn signature(media: &MediaSource, demand_only: bool) -> (MediaId, &SourceInfo, bool, bool) {
            (
                media.id(),
                media.fingerprint(),
                media.is_offline(),
                demand_only,
            )
        }
        if self
            .sources
            .first()
            .is_none_or(|source| source.key.origin == session.origin())
            && self
                .sources
                .iter()
                .map(|source| signature(&source.media, source.demand_only))
                .eq(session
                    .media_in_use()
                    .map(|media| signature(media, take_media.contains(&media.id()))))
        {
            return;
        }
        self.sources = session
            .media_in_use()
            .map(|media| {
                let mut hash = DefaultHasher::new();
                media.fingerprint().hash(&mut hash);
                Source {
                    key: SourceKey {
                        origin: session.origin(),
                        media: media.id(),
                    },
                    fingerprint: hash.finish(),
                    media: media.clone(),
                    demand_only: take_media.contains(&media.id()),
                    #[cfg(test)]
                    build_steps: Default::default(),
                }
            })
            .collect();
        let sources = &self.sources;
        let current = |id: SourceKey, fingerprint| {
            sources
                .binary_search_by_key(&id.media, |source| source.key.media)
                .is_ok_and(|ix| sources[ix].key == id && sources[ix].fingerprint == fingerprint)
        };
        self.ready
            .retain(|key, _| current(key.source_id, key.fingerprint));
        self.peaks
            .retain(|key, _| current(key.source_id, key.fingerprint));
        self.failed.clear();
        self.version += 1;
    }

    fn retry(&mut self, media: MediaId) {
        if self.failed.remove(&media).is_some() {
            self.version += 1;
            self.publish();
        }
    }

    #[cfg(test)]
    pub(crate) fn build_steps(&self) -> usize {
        self.sources
            .iter()
            .map(|source| source.build_steps.load(Ordering::Relaxed))
            .sum()
    }

    #[cfg(test)]
    pub(crate) fn source_steps(&self, id: MediaId) -> usize {
        self.source(id)
            .map_or(0, |source| source.build_steps.load(Ordering::Relaxed))
    }

    fn publish(&mut self) {
        self.sent_version = self.version;
        let demand = if self.buffering {
            Vec::new()
        } else {
            self.demand
                .iter()
                .copied()
                .filter(|key| !self.ready.contains_key(key))
                .collect()
        };
        let edges = if self.buffering {
            Vec::new()
        } else {
            self.edges
                .iter()
                .copied()
                .filter(|key| !self.peaks.contains_key(key))
                .collect()
        };
        if let Err(error) = self.work.force_send(Work {
            version: self.version,
            sources: self.sources.clone(),
            demand,
            edges,
            buffering: self.buffering,
        }) {
            eprintln!("Could not refresh Foil waveforms: {error}");
        }
    }

    // A seek and Stop can both happen before the next engine notification.
    // Publish each transition using the latest viewport, independent of layout.
    pub(crate) fn set_buffering(&mut self, buffering: bool) {
        if self.buffering != buffering {
            self.buffering = buffering;
            self.publish();
        }
    }

    pub(crate) fn demand(&mut self, views: Vec<WaveSpan>) {
        let mut keys = Vec::new();
        let mut unique = HashSet::new();
        let mut edges = HashSet::new();
        for view in views {
            if let Some(source) = self.source(view.media)
                && !source.media.is_offline()
            {
                let (interior, partial) = view.buckets(source, view.frames.clone());
                edges.extend(partial.into_iter().flatten());
                for address in view.addresses(interior) {
                    let key = source.tile(address);
                    if unique.insert(key) {
                        keys.push(key);
                    }
                }
            }
        }
        if self.demand == keys && self.edges == edges && self.version == self.sent_version {
            return;
        }
        // Publish even if the geometry did not change after a structure update.
        self.ready.retain(|key, _| unique.contains(key));
        self.peaks.retain(|key, _| edges.contains(key));
        self.edges = edges;
        self.requested = unique;
        self.demand = keys;
        self.publish();
    }

    fn source(&self, id: MediaId) -> Option<&Source> {
        let ix = self
            .sources
            .binary_search_by_key(&id, |source| source.key.media)
            .ok()?;
        Some(&self.sources[ix])
    }

    pub(crate) fn status(&self, span: &WaveSpan) -> Option<Message> {
        let Some(source) = self
            .source(span.media)
            .filter(|source| !source.media.is_offline())
        else {
            return Some(m::UNAVAILABLE);
        };
        if let Some(failed) = self.failed.get(&span.media) {
            Some(if failed.unavailable {
                m::UNAVAILABLE
            } else {
                m::WAVEFORM_FAILED
            })
        } else {
            let (interior, edges) = span.buckets(source, span.frames.clone());
            let ready = edges
                .into_iter()
                .flatten()
                .all(|key| self.peaks.contains_key(&key))
                && span
                    .addresses(interior)
                    .all(|address| self.ready.contains_key(&source.tile(address)));
            (!ready).then_some(m::BUILDING)
        }
    }
}

/// A projection of just the portion of a source covered by this drawing surface.
#[derive(Clone)]
pub(crate) struct WaveSpan {
    media: MediaId,
    start: f64,
    end: f64,
    frames: Range<u64>,
    clip_frames: Range<u64>,
    level: u8,
    columns: Option<Columns>,
}

/// Columns that are not evenly spaced in the source, because the tempo changes
/// under a beat-linear surface or the audio is warped, are each located through song time.
#[derive(Clone)]
struct Columns {
    map: TempoMap,
    scale: AxisScale,
    /// The drawn part of the surface in axis units: beats or seconds.
    drawn: Range<f64>,
    placed: Placed,
}

/// Where a source range sounds in the song.
#[derive(Clone)]
struct Placed {
    warp: AudioWarp,
    source: Range<Time>,
    time: Range<Time>,
    frame_ticks: u64,
}

impl Placed {
    /// The exact native frame heard at `at`; the clip edges are the source edges.
    fn frame(&self, at: Time) -> f64 {
        let source = if at <= self.time.start {
            self.source.start
        } else if at >= self.time.end {
            self.source.end
        } else {
            self.warp.source_at(at).map_or(self.source.start, |source| {
                source.clamp(self.source.start, self.source.end)
            })
        };
        source.ticks() as f64 / self.frame_ticks as f64
    }
}

impl Columns {
    fn frame(&self, fraction: f64) -> f64 {
        let at = self.drawn.start + (self.drawn.end - self.drawn.start) * fraction;
        let time = match self.scale {
            AxisScale::Beats => self.map.time_at(at).unwrap_or(self.placed.time.start),
            AxisScale::Time => Time::from_ticks((at * TICKS_PER_SECOND as f64).round() as u64),
        };
        self.placed.frame(time)
    }

    /// The frames the whole surface would span at its densest-zoomed column, sampled
    /// finely enough for any tempo change that is wider than a few pixels.
    fn finest(&self, device_width: f64) -> f64 {
        const SAMPLES: f64 = 256.;
        let samples = device_width.ceil().clamp(1., SAMPLES) as usize;
        let mut previous = self.frame(0.);
        let mut finest = f64::INFINITY;
        for sample in 1..=samples {
            let next = self.frame(sample as f64 / samples as f64);
            finest = finest.min(next - previous);
            previous = next;
        }
        finest * samples as f64
    }
}

impl WaveSpan {
    /// `axis` supplies the tempo map and scale; `visible` is the drawn beat range.
    pub(crate) fn new(
        clip: &Clip,
        axis: &TimeAxis,
        visible: Range<f64>,
        device_width: f64,
    ) -> Option<Self> {
        let Material::Wav(media) = clip.material() else {
            return None;
        };
        let source = clip.source_time_range()?;
        // The clip knows its native rate only through its frame bounds.
        let frame_ticks = (source.end.ticks() as f64 / clip.source_frame_bounds()?.end).round();
        Self::placed(
            *media,
            Placed {
                warp: clip.audio_warp()?.clone(),
                source,
                time: clip.time_range()?,
                frame_ticks: frame_ticks as u64,
            },
            axis,
            visible,
            device_width,
        )
    }

    /// A whole take of a source with `rate_hz`.
    pub(crate) fn for_take(
        take: &Take,
        rate_hz: u32,
        axis: &TimeAxis,
        visible: Range<f64>,
        device_width: f64,
    ) -> Option<Self> {
        Self::placed(
            take.media(),
            Placed {
                warp: take.audio_warp().clone(),
                source: take.source_time_range(),
                time: take.time_range(),
                frame_ticks: Time::from_frames(1, rate_hz).ok()?.ticks(),
            },
            axis,
            visible,
            device_width,
        )
    }

    fn placed(
        media: MediaId,
        placed: Placed,
        axis: &TimeAxis,
        visible: Range<f64>,
        device_width: f64,
    ) -> Option<Self> {
        let map = axis.map();
        let beats = map.beat_at(placed.time.start)..map.beat_at(placed.time.end);
        let visible = visible.start.max(beats.start)..visible.end.min(beats.end);
        if visible.is_empty() || device_width <= 0. {
            return None;
        }
        // Clip edges are exact; only an interior cut goes through the tempo map.
        let first = if visible.start == beats.start {
            placed.time.start
        } else {
            map.time_at(visible.start).ok()?
        };
        let last = if visible.end == beats.end {
            placed.time.end
        } else {
            map.time_at(visible.end).ok()?
        };
        let start = placed.frame(first);
        let end = placed.frame(last);
        let clip_frames = placed.source.start.ticks() / placed.frame_ticks
            ..placed.source.end.ticks().div_ceil(placed.frame_ticks);
        let frames =
            (start.floor() as u64).max(clip_frames.start)..(end.ceil() as u64).min(clip_frames.end);
        if frames.is_empty() {
            return None;
        }
        let scale = axis.scale();
        let uneven =
            !placed.warp.is_identity() || (scale == AxisScale::Beats && !map.is_constant());
        let columns = uneven.then(|| Columns {
            map: map.clone(),
            scale,
            drawn: match scale {
                AxisScale::Beats => visible.clone(),
                AxisScale::Time => first.seconds()..last.seconds(),
            },
            placed,
        });
        let finest = columns
            .as_ref()
            .map_or(end - start, |columns| columns.finest(device_width));
        // A subpixel clip still occupies one waveform column. This also keeps
        // the requested bucket within the levels built for the source.
        let level = level_for_frames_per_pixel(finest / device_width.max(1.));
        Some(Self {
            media,
            start,
            end,
            frames,
            clip_frames,
            level,
            columns,
        })
    }

    /// The source frames under one of `columns` equal-width columns of the surface.
    pub(crate) fn column_frames(&self, column: usize, columns: usize) -> Range<u64> {
        let edge = |column: usize| match &self.columns {
            Some(uneven) => uneven.frame(column as f64 / columns as f64),
            None => self.start + column as f64 * ((self.end - self.start) / columns as f64),
        };
        let first = edge(column).floor() as u64;
        let end = edge(column + 1).ceil() as u64;
        first.max(self.frames.start)..end.min(self.frames.end)
    }

    // Only a real edit boundary invalidates a bucket. Scrolling and pixel
    // boundaries merely select which of those same peaks are needed.
    fn buckets(
        &self,
        source: &Source,
        mut frames: Range<u64>,
    ) -> (Range<u64>, [Option<EdgeKey>; 2]) {
        let width = bucket_frames(self.level).expect("level selected by frames per pixel");
        let clip = &self.clip_frames;
        let key = |first, end| EdgeKey {
            source_id: source.key,
            fingerprint: source.fingerprint,
            first,
            end,
        };
        let mut edges = [None; 2];
        if !clip.start.is_multiple_of(width) {
            let end = (clip.start.div_ceil(width) * width).min(clip.end);
            if frames.start < end {
                edges[0] = Some(key(clip.start, end));
                frames.start = end;
            }
        }
        if !frames.is_empty()
            && !clip.end.is_multiple_of(width)
            && clip.end < source.media.fingerprint().total_frames()
        {
            let first = clip.end / width * width;
            if first < frames.end {
                edges[1] = Some(key(first, clip.end));
                frames.end = first;
            }
        }
        (frames, edges)
    }

    fn addresses(&self, frames: Range<u64>) -> impl Iterator<Item = TileAddress> + '_ {
        let span = bucket_frames(self.level)
            .unwrap_or(256)
            .saturating_mul(TILE_BUCKETS as u64);
        let start = frames.start / span;
        let end = if frames.is_empty() {
            start
        } else {
            frames.end.div_ceil(span)
        };
        (start..end).map(|tile_index| TileAddress {
            level: self.level,
            tile_index,
        })
    }

    pub(crate) fn peak(&self, column: usize, columns: usize, waves: &Waveforms) -> Option<Peak> {
        let frames = self.column_frames(column, columns);
        if frames.is_empty() {
            return None;
        }
        let source = waves.source(self.media)?;
        let (interior, edges) = self.buckets(source, frames);
        let mut peak = if interior.is_empty() {
            None
        } else {
            Some(aggregate_range(self.level, interior, |tile_index| {
                let key = source.tile(TileAddress {
                    level: self.level,
                    tile_index,
                });
                waves.ready.get(&key).map(AsRef::as_ref)
            })?)
        };
        for edge in edges.into_iter().flatten() {
            let partial = *waves.peaks.get(&edge)?;
            peak = Some(peak.map_or(partial, |p| p.merge(partial)));
        }
        peak
    }
}

struct Job {
    index: usize,
    builder: PeakBuilder<SourceKey>,
}

const EDGE_BLOCK_FRAMES: usize = 2_048;

struct EdgeJob {
    key: EdgeKey,
    next_frame: u64,
    peak: Peak,
    wav: WavReader,
}

impl EdgeJob {
    fn open(key: EdgeKey, source: &Source) -> anyhow::Result<Self> {
        Ok(Self {
            key,
            next_frame: key.first,
            peak: Peak {
                min: f32::INFINITY,
                max: f32::NEG_INFINITY,
            },
            wav: open_wav(source)?,
        })
    }

    fn step(
        &mut self,
        source: &Source,
        scratch: &mut [f32; EDGE_BLOCK_FRAMES * 2],
    ) -> Result<(), (bool, anyhow::Error)> {
        #[cfg(test)]
        source.build_steps.fetch_add(1, Ordering::Relaxed);
        validate(source.media.fingerprint()).map_err(|error| (true, error))?;
        let frames = (self.key.end - self.next_frame).min(EDGE_BLOCK_FRAMES as u64) as usize;
        let channels = usize::from(self.wav.info().channels);
        let samples = &mut scratch[..frames * channels];
        let read = self
            .wav
            .read_at(self.next_frame, samples)
            .map_err(|error| (false, anyhow::Error::from(error)))?;
        if read != frames {
            return Err((
                false,
                anyhow::anyhow!("Unexpected end of WAV while building waveform"),
            ));
        }
        for &sample in samples.iter() {
            self.peak.min = self.peak.min.min(sample);
            self.peak.max = self.peak.max.max(sample);
        }
        self.next_frame += frames as u64;
        Ok(())
    }
}

fn validate(info: &SourceInfo) -> anyhow::Result<()> {
    let metadata = fs::metadata(info.path())?;
    anyhow::ensure!(
        metadata.is_file()
            && metadata.len() == info.byte_len()
            && metadata.modified()? == info.modified(),
        "Original WAV has changed"
    );
    Ok(())
}

fn open_wav(source: &Source) -> anyhow::Result<WavReader> {
    let info = source.media.fingerprint();
    validate(info)?;
    let wav = WavReader::open(info.path())?;
    let header = *wav.info();
    anyhow::ensure!(
        header.file_len_bytes == info.byte_len()
            && header.sample_rate_hz == info.rate_hz()
            && header.channels == info.channels()
            && header.frame_count == info.total_frames()
            && pcm_format(header) == info.format(),
        "Original WAV has changed"
    );
    Ok(wav)
}

fn open(source: &Source, index: usize) -> anyhow::Result<Job> {
    Ok(Job {
        index,
        builder: PeakBuilder::new(source.key, source.fingerprint, open_wav(source)?),
    })
}

fn source_index(sources: &[Source], key: SourceKey, fingerprint: u64) -> Option<usize> {
    let index = sources
        .binary_search_by_key(&key.media, |source| source.key.media)
        .ok()?;
    let source = &sources[index];
    (source.key == key && source.fingerprint == fingerprint).then_some(index)
}

async fn run(work: Receiver<Work>, updates: Sender<Update>, cancelled: Arc<AtomicBool>) {
    let directory = match tempfile::tempdir() {
        Ok(directory) => Some(directory),
        Err(error) => {
            if updates
                .send(Update::Warning(
                    notice!(m::cache_warning, error = error => detail),
                ))
                .await
                .is_err()
            {
                return;
            }
            None
        }
    };
    let mut cache = PeakCache::new(directory.as_ref().map(tempfile::TempDir::path));
    let mut sequential = None;
    let mut priority: Option<Job> = None;
    let mut edge: Option<(usize, EdgeJob)> = None;
    let mut edge_scratch = [0.0; EDGE_BLOCK_FRAMES * 2];
    let mut next_edge = 0;
    let mut next_source = 0;
    let mut active: Option<Work> = None;
    let mut queued = None;
    let mut failed = HashSet::new();
    let mut missing = VecDeque::new();
    let mut changed_demand = false;
    let mut validated_version = None;
    let mut demanded_media = HashSet::new();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        let message = if active.is_none() {
            match work.recv().await {
                Ok(work) => Some(work),
                Err(_) => return,
            }
        } else {
            queued.take().or_else(|| work.try_recv().ok())
        };
        if let Some(message) = message {
            let new_structure = active
                .as_ref()
                .is_none_or(|current| current.version != message.version);
            changed_demand = true;
            if new_structure {
                sequential = None;
                priority = None;
                edge = None;
                next_source = 0;
                failed.clear();
            }
            active = Some(message);
        }
        let Some(current) = &mut active else {
            continue;
        };
        if let Some(warning) = cache.take_warning()
            && updates
                .send(Update::Warning(
                    notice!(m::cache_warning, error = warning => detail),
                ))
                .await
                .is_err()
        {
            return;
        }
        // Check for read-ahead pressure between edge blocks and base tiles.
        if current.buffering {
            let Ok(message) = work.recv().await else {
                return;
            };
            queued = Some(message);
            continue;
        }
        // Load disk hits once for this viewport. A high-level miss can span many
        // base tiles; don't keep looking up unrelated misses as it progresses.
        if std::mem::take(&mut changed_demand) {
            // A cache hit can't make a missing source available. Validate eagerly
            // built sources on a new structure, and any requested source before reuse.
            let new_structure = validated_version.replace(current.version) != Some(current.version);
            demanded_media.clear();
            demanded_media.extend(current.demand.iter().map(|key| key.source_id.media));
            demanded_media.extend(current.edges.iter().map(|key| key.source_id.media));
            for source in current.sources.iter().filter(|source| {
                (new_structure && !source.demand_only) || demanded_media.contains(&source.key.media)
            }) {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if !failed.contains(&source.key.media)
                    && let Err(error) = validate(source.media.fingerprint())
                {
                    failed.insert(source.key.media);
                    if !report_failure(&updates, current.version, source, true, &error).await {
                        return;
                    }
                }
            }
            next_edge = 0;
            if let Some((_, job)) = &edge {
                if failed.contains(&job.key.source_id.media) || !current.edges.contains(&job.key) {
                    edge = None;
                } else {
                    current.edges.retain(|key| *key != job.key);
                }
            }
            missing.clear();
            for &key in &current.demand {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if failed.contains(&key.source_id.media) {
                    continue;
                }
                let Some(index) = source_index(&current.sources, key.source_id, key.fingerprint)
                else {
                    continue;
                };
                if let Some(tile) = cache.get(key) {
                    if updates
                        .send(Update::Tile(current.version, key, tile))
                        .await
                        .is_err()
                    {
                        return;
                    }
                } else {
                    missing.push_back((index, key));
                }
            }
        }
        while edge.is_none()
            && let Some(&key) = current.edges.get(next_edge)
        {
            next_edge += 1;
            if failed.contains(&key.source_id.media) {
                continue;
            }
            let Some(index) = source_index(&current.sources, key.source_id, key.fingerprint) else {
                continue;
            };
            let source = &current.sources[index];
            match EdgeJob::open(key, source) {
                Ok(job) => edge = Some((index, job)),
                Err(error) => {
                    failed.insert(source.key.media);
                    if !report_failure(&updates, current.version, source, true, &error).await {
                        return;
                    }
                }
            }
        }
        while edge.is_none()
            && let Some(&(_, key)) = missing.front()
        {
            if failed.contains(&key.source_id.media) {
                missing.pop_front();
            } else if let Some(tile) = cache.get(key) {
                missing.pop_front();
                if updates
                    .send(Update::Tile(current.version, key, tile))
                    .await
                    .is_err()
                {
                    return;
                }
            } else {
                break;
            }
        }
        if let Some((index, job)) = &mut edge {
            let source = &current.sources[*index];
            // Even the last read yields before publishing, so a newer viewport
            // can keep this finished job or discard it without another read.
            if job.next_frame == job.key.end {
                if updates
                    .send(Update::Edge(current.version, job.key, job.peak))
                    .await
                    .is_err()
                {
                    return;
                }
                edge = None;
            } else if let Err((unavailable, error)) = job.step(source, &mut edge_scratch) {
                failed.insert(source.key.media);
                if !report_failure(&updates, current.version, source, unavailable, &error).await {
                    return;
                }
                edge = None;
            }
        } else if let Some(&(index, key)) = missing.front() {
            let source = &current.sources[index];
            let job = &mut priority;
            if job.as_ref().is_none_or(|job| job.index != index) {
                match open(source, index) {
                    Ok(open) => *job = Some(open),
                    Err(error) => {
                        failed.insert(source.key.media);
                        if !report_failure(&updates, current.version, source, true, &error).await {
                            return;
                        }
                    }
                }
            }
            if let Some(job) = job.as_mut().filter(|job| job.index == index) {
                job.builder.prioritize([key.address]);
                if let Err(error) = step(job, source, &mut cache, &cancelled) {
                    failed.insert(source.key.media);
                    if !report_failure(&updates, current.version, source, error.0, &error.1).await {
                        return;
                    }
                }
            }
        } else if let Some(source) = current.sources.get(next_source) {
            if source.demand_only || failed.contains(&source.key.media) {
                next_source += 1;
                sequential = None;
                continue;
            }
            if sequential.is_none() {
                match open(source, next_source) {
                    Ok(open) => sequential = Some(open),
                    Err(error) => {
                        failed.insert(source.key.media);
                        if !report_failure(&updates, current.version, source, true, &error).await {
                            return;
                        }
                    }
                }
            }
            if let Some(job) = &mut sequential {
                match step(job, source, &mut cache, &cancelled) {
                    Ok(foil_dsp::peaks::BuildStep::Complete) => {
                        next_source += 1;
                        sequential = None;
                    }
                    Ok(_) => {}
                    Err((unavailable, error)) => {
                        failed.insert(source.key.media);
                        if !report_failure(&updates, current.version, source, unavailable, &error)
                            .await
                        {
                            return;
                        }
                    }
                }
            }
        } else {
            if let Some(warning) = cache.take_warning()
                && updates
                    .send(Update::Warning(
                        notice!(m::cache_warning, error = warning => detail),
                    ))
                    .await
                    .is_err()
            {
                return;
            }
            // Keep the current generation and completion index while idle.
            let Ok(message) = work.recv().await else {
                return;
            };
            queued = Some(message);
        }
        // Returning Pending at a read boundary lets interactive work run first.
        let mut yielded = false;
        std::future::poll_fn(|cx| {
            if std::mem::replace(&mut yielded, true) {
                Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
    }
}

fn step(
    job: &mut Job,
    source: &Source,
    cache: &mut PeakCache<SourceKey>,
    cancelled: &AtomicBool,
) -> Result<foil_dsp::peaks::BuildStep, (bool, anyhow::Error)> {
    #[cfg(test)]
    source.build_steps.fetch_add(1, Ordering::Relaxed);
    validate(source.media.fingerprint()).map_err(|error| (true, error))?;
    job.builder
        .step(cache, cancelled)
        .map_err(|error: WavError| (false, error.into()))
}

async fn report_failure(
    updates: &Sender<Update>,
    version: u64,
    source: &Source,
    unavailable: bool,
    error: &anyhow::Error,
) -> bool {
    let path = source.media.fingerprint().path().to_owned();
    let detail = if unavailable {
        notice!(m::media_error, captured_path = path => ref, error = error => detail)
    } else {
        notice!(m::waveform_error, captured_path = path => ref, error = error => detail)
    };
    updates
        .send(Update::Failure(
            version,
            source.key.media,
            Failure {
                unavailable,
                detail,
            },
        ))
        .await
        .is_ok()
}

impl FoilApp {
    pub(crate) fn waveform_feedback(
        &self,
        span: &WaveSpan,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let waves = self.waveforms.as_ref()?;
        let status = waves.status(span)?.text(cx);
        let media = span.media;
        let action = if self
            .session
            .media(media)
            .is_some_and(MediaSource::is_offline)
        {
            Some(
                button(format!("media-locate-{media:?}"), project::LOCATE.text(cx))
                    .disabled(!self.allows_locate_media())
                    .on_click(cx.listener(move |app, _, w, cx| {
                        app.locate_media(media, w, cx);
                        cx.stop_propagation();
                    })),
            )
        } else {
            waves
                .failed
                .get(&media)
                .map(|failure| self.waveform_retry(media, failure.detail.render(cx), cx))
        };
        let p = palette(cx);
        Some(
            row()
                .gap_1()
                .min_w_0()
                .text_color(p.secondary)
                .child(
                    div()
                        .id("waveform-state")
                        .test_support()
                        .truncate()
                        .role(Role::Status)
                        .aria_label(status)
                        .child(status),
                )
                .when_some(action, |d, action| {
                    d.child(
                        div()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(action),
                    )
                })
                .into_any_element(),
        )
    }

    fn waveform_retry(
        &self,
        media: MediaId,
        detail: SharedString,
        cx: &mut Context<Self>,
    ) -> Button {
        button(
            SharedString::from(format!("waveform-retry-{media:?}")),
            m::RETRY.text(cx),
        )
        .tooltip(detail)
        .on_click(cx.listener(move |app, _, _, cx| {
            if let Some(waves) = &mut app.waveforms {
                waves.retry(media);
                cx.notify();
            }
            cx.stop_propagation();
        }))
    }
}
