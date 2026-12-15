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
use foil_dsp::{
    peaks::{
        Peak, PeakBuilder, PeakCache, PeakKey, PeakTile, TILE_BUCKETS, TileAddress,
        aggregate_range, bucket_frames, level_for_frames_per_pixel,
    },
    wav::{WavError, WavReader},
};
use foil_project::session::{Clip, Material, MediaId, MediaSource, Session, SourceInfo};
use gpui_kit::{component::button::Button, prelude::*, *};

use crate::{
    arrange::{FoilApp, button, row},
    import::pcm_format,
    messages::import as m,
    theme::palette,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SourceKey {
    origin: u64,
    media: MediaId,
}

type TileKey = PeakKey<SourceKey>;

struct Source {
    key: SourceKey,
    fingerprint: u64,
    media: MediaSource,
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
    buffering: bool,
}

#[derive(Clone)]
struct Failure {
    unavailable: bool,
    detail: SharedString,
}

enum Update {
    Tile(u64, TileKey, Arc<PeakTile>),
    Failure(u64, MediaId, Failure),
    Warning(SharedString),
}

pub(crate) struct Waveforms {
    sources: Arc<[Source]>,
    version: u64,
    sent_version: u64,
    buffering: bool,
    demand: Vec<TileKey>,
    requested: HashSet<TileKey>,
    ready: HashMap<TileKey, Arc<PeakTile>>,
    failed: HashMap<MediaId, Failure>,
    warning: Option<SharedString>,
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
                self.failed.insert(id, failure);
                true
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

    pub(crate) fn warning(&self) -> Option<&SharedString> {
        self.warning.as_ref()
    }

    pub(crate) fn reconcile(&mut self, session: &Session) {
        self.sources = session
            .media_sources()
            .iter()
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
                    #[cfg(test)]
                    build_steps: Default::default(),
                }
            })
            .collect();
        let sources = &self.sources;
        self.ready.retain(|key, _| {
            sources
                .binary_search_by_key(&key.source_id.media, |source| source.key.media)
                .is_ok_and(|ix| {
                    sources[ix].key == key.source_id && sources[ix].fingerprint == key.fingerprint
                })
        });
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
        if let Err(error) = self.work.force_send(Work {
            version: self.version,
            sources: self.sources.clone(),
            demand,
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
        for view in views {
            if let Some(source) = self.source(view.media) {
                for address in view.addresses() {
                    let key = source.tile(address);
                    if unique.insert(key) {
                        keys.push(key);
                    }
                }
            }
        }
        if self.demand == keys && self.version == self.sent_version {
            return;
        }
        // Publish even if the geometry did not change after a structure update.
        self.ready.retain(|key, _| unique.contains(key));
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

    fn tile(&self, view: &WaveSpan, address: TileAddress) -> Option<&PeakTile> {
        let source = self.source(view.media)?;
        self.ready.get(&source.tile(address)).map(AsRef::as_ref)
    }

    pub(crate) fn status(&self, span: &WaveSpan) -> Option<&'static str> {
        if let Some(failed) = self.failed.get(&span.media) {
            Some(if failed.unavailable {
                m::UNAVAILABLE
            } else {
                m::WAVEFORM_FAILED
            })
        } else if span
            .addresses()
            .all(|address| self.tile(span, address).is_some())
        {
            None
        } else {
            Some(m::BUILDING)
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
    level: u8,
}

impl WaveSpan {
    pub(crate) fn new(
        clip: &Clip,
        beats: &Range<f64>,
        visible: Range<f64>,
        device_width: f64,
    ) -> Option<Self> {
        let Material::Wav(media) = clip.material() else {
            return None;
        };
        let source = clip.source_frames()?;
        if visible.is_empty() || device_width <= 0. {
            return None;
        }
        let frames_per_beat = (source.end - source.start) as f64 / (beats.end - beats.start);
        let start = source.start as f64 + (visible.start - beats.start) * frames_per_beat;
        let end = (source.start as f64 + (visible.end - beats.start) * frames_per_beat)
            .min(source.end as f64);
        let frames = (start.floor() as u64).max(source.start)..(end.ceil() as u64).min(source.end);
        let level = level_for_frames_per_pixel((end - start) / device_width);
        Some(Self {
            media: *media,
            start,
            end,
            frames,
            level,
        })
    }

    fn addresses(&self) -> impl Iterator<Item = TileAddress> + '_ {
        let span = bucket_frames(self.level)
            .unwrap_or(256)
            .saturating_mul(TILE_BUCKETS as u64);
        (self.frames.start / span..self.frames.end.div_ceil(span)).map(|tile_index| TileAddress {
            level: self.level,
            tile_index,
        })
    }

    pub(crate) fn peak(&self, column: usize, columns: usize, waves: &Waveforms) -> Option<Peak> {
        let advance = (self.end - self.start) / columns as f64;
        let first = (self.start + column as f64 * advance).floor() as u64;
        let end = (self.start + (column + 1) as f64 * advance).ceil() as u64;
        aggregate_range(
            self.level,
            first.max(self.frames.start)..end.min(self.frames.end),
            |tile_index| {
                waves.tile(
                    self,
                    TileAddress {
                        level: self.level,
                        tile_index,
                    },
                )
            },
        )
    }
}

struct Job {
    index: usize,
    builder: PeakBuilder<SourceKey>,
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

fn open(source: &Source, index: usize) -> anyhow::Result<Job> {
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
    Ok(Job {
        index,
        builder: PeakBuilder::new(source.key, source.fingerprint, wav),
    })
}

async fn run(work: Receiver<Work>, updates: Sender<Update>, cancelled: Arc<AtomicBool>) {
    let directory = match tempfile::tempdir() {
        Ok(directory) => Some(directory),
        Err(error) => {
            if updates
                .send(Update::Warning(m::cache_warning(&error).into()))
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
                next_source = 0;
                failed.clear();
            }
            active = Some(message);
        }
        let Some(current) = &active else {
            continue;
        };
        if let Some(warning) = cache.take_warning()
            && updates
                .send(Update::Warning(warning.to_string().into()))
                .await
                .is_err()
        {
            return;
        }
        // Check for read-ahead pressure between base tiles, before any more disk work.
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
            // A cache hit can't make a missing source available. Check every source
            // on a new structure, and the requested sources before reusing tiles.
            let validate_all = validated_version.replace(current.version) != Some(current.version);
            demanded_media.clear();
            if !validate_all {
                demanded_media.extend(current.demand.iter().map(|key| key.source_id.media));
            }
            for source in current
                .sources
                .iter()
                .filter(|source| validate_all || demanded_media.contains(&source.key.media))
            {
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
            missing.clear();
            for &key in &current.demand {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if failed.contains(&key.source_id.media) {
                    continue;
                }
                if let Some(tile) = cache.get(key) {
                    if updates
                        .send(Update::Tile(current.version, key, tile))
                        .await
                        .is_err()
                    {
                        return;
                    }
                } else {
                    missing.push_back(key);
                }
            }
        }
        while let Some(&key) = missing.front() {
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
        if let Some(&key) = missing.front() {
            let Ok(index) = current
                .sources
                .binary_search_by_key(&key.source_id.media, |source| source.key.media)
            else {
                continue;
            };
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
            if failed.contains(&source.key.media) {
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
                    .send(Update::Warning(warning.to_string().into()))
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
        // Returning Pending at a base tile boundary lets interactive work run first.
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
    let path = source.media.fingerprint().path();
    let detail = if unavailable {
        m::media_error(path, error)
    } else {
        m::waveform_error(path, error)
    };
    updates
        .send(Update::Failure(
            version,
            source.key.media,
            Failure {
                unavailable,
                detail: detail.into(),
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
        let status = waves.status(span)?;
        let failed = waves.failed.get(&span.media);
        let media = span.media;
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
                .when_some(failed, |d, failure| {
                    d.child(self.waveform_retry(media, failure.detail.clone(), cx))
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
            m::RETRY,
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
