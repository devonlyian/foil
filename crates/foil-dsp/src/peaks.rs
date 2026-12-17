use std::{
    borrow::Borrow,
    collections::{BTreeMap, HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    hash::Hash,
    io::{self, Read, Seek, Write},
    mem,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use thiserror::Error;

use crate::wav::{WavError, WavReader};

pub const BASE_BUCKET_FRAMES: u64 = 256;
pub const TILE_BUCKETS: usize = 1024;
pub const MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
pub const DISK_LIMIT_BYTES: usize = 512 * 1024 * 1024;
const BASE_TILE_FRAMES: u64 = BASE_BUCKET_FRAMES * TILE_BUCKETS as u64;
const BATCH_FRAMES: usize = BASE_BUCKET_FRAMES as usize * 8;
const MAX_LEVEL: u8 = 55;
const RECORD_BYTES: usize = TILE_BUCKETS * 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Peak {
    pub min: f32,
    pub max: f32,
}

impl Peak {
    pub fn merge(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }
}

#[derive(Debug)]
pub struct PeakTile {
    buckets: [Peak; TILE_BUCKETS],
    len: u16,
}

impl Default for PeakTile {
    fn default() -> Self {
        Self {
            buckets: [Peak { min: 0.0, max: 0.0 }; TILE_BUCKETS],
            len: 0,
        }
    }
}

impl PeakTile {
    pub fn peaks(&self) -> &[Peak] {
        &self.buckets[..usize::from(self.len)]
    }

    fn push(&mut self, peak: Peak) {
        self.buckets[usize::from(self.len)] = peak;
        self.len += 1;
    }

    fn is_full(&self) -> bool {
        usize::from(self.len) == TILE_BUCKETS
    }

    fn read(path: &Path, len: u16) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut bytes = [0; RECORD_BYTES];
        file.read_exact(&mut bytes)?;
        let mut tile = Self {
            len,
            ..Self::default()
        };
        for (out, bytes) in tile
            .buckets
            .iter_mut()
            .zip(bytes.as_chunks::<8>().0)
            .take(usize::from(len))
        {
            let min = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let max = f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            if !min.is_finite() || !max.is_finite() || min > max {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid peak tile samples",
                ));
            }
            *out = Peak { min, max };
        }
        Ok(tile)
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let mut bytes = [0; RECORD_BYTES];
        for (peak, bytes) in self.peaks().iter().zip(bytes.as_chunks_mut::<8>().0) {
            bytes[..4].copy_from_slice(&peak.min.to_le_bytes());
            bytes[4..].copy_from_slice(&peak.max.to_le_bytes());
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?
            .write_all(&bytes)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TileAddress {
    pub level: u8,
    pub tile_index: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PeakKey<K> {
    pub source_id: K,
    pub fingerprint: u64,
    pub address: TileAddress,
}

pub fn bucket_frames(level: u8) -> Option<u64> {
    (level <= MAX_LEVEL).then(|| BASE_BUCKET_FRAMES << level)
}

/// Selects the largest bucket no wider than a device pixel, with a minimum of 256 frames.
pub fn level_for_frames_per_pixel(frames_per_pixel: f64) -> u8 {
    let buckets_per_pixel = (frames_per_pixel / BASE_BUCKET_FRAMES as f64) as u64;
    buckets_per_pixel
        .checked_ilog2()
        .unwrap_or(0)
        .min(u32::from(MAX_LEVEL)) as u8
}

/// Aggregates the full buckets intersecting a half-open source frame range.
/// Missing data returns `None`, not a sample value of zero.
pub fn aggregate_range<T: Borrow<PeakTile>>(
    level: u8,
    frames: Range<u64>,
    mut tile_at: impl FnMut(u64) -> Option<T>,
) -> Option<Peak> {
    if frames.is_empty() {
        return None;
    }
    let bucket_frames = bucket_frames(level)?;
    let mut first_bin = frames.start / bucket_frames;
    let last_bin = (frames.end - 1) / bucket_frames;
    let mut peak = None;
    while first_bin <= last_bin {
        let tile_index = first_bin / TILE_BUCKETS as u64;
        let tile_start = tile_index * TILE_BUCKETS as u64;
        let start = (first_bin - tile_start) as usize;
        let end = ((last_bin - tile_start + 1).min(TILE_BUCKETS as u64)) as usize;
        let tile = tile_at(tile_index)?;
        let bins = tile.borrow().peaks().get(start..end)?;
        peak = bins.iter().copied().chain(peak).reduce(Peak::merge);
        first_bin = tile_start + end as u64;
    }
    peak
}

#[derive(Debug, Error)]
#[error("Waveform disk cache unavailable; using memory only: {0}")]
pub struct CacheWarning(#[source] io::Error);

/// Session-local cache. The optional directory is owned and cleaned up by the caller.
/// The disk completion index only records tiles after a complete write.
pub struct PeakCache<K> {
    memory: Lru<PeakKey<K>, Arc<PeakTile>>,
    disk: Option<Disk<K>>,
    warning: Option<CacheWarning>,
    memory_capacity: usize,
}

impl<K: Copy + Eq + Hash> PeakCache<K> {
    pub fn new(directory: Option<&Path>) -> Self {
        Self::with_limits(directory, MEMORY_LIMIT_BYTES, DISK_LIMIT_BYTES)
    }

    fn with_limits(directory: Option<&Path>, memory_bytes: usize, disk_bytes: usize) -> Self {
        let disk = directory
            .map(|directory| Disk::new(directory, disk_bytes / RECORD_BYTES))
            .transpose();
        let (disk, warning) = match disk {
            Ok(disk) => (disk, None),
            Err(err) => (None, Some(CacheWarning(err))),
        };
        Self {
            memory: Lru::default(),
            disk,
            warning,
            memory_capacity: memory_bytes
                / (mem::size_of::<PeakTile>() + 2 * mem::size_of::<usize>()),
        }
    }

    pub fn take_warning(&mut self) -> Option<CacheWarning> {
        self.warning.take()
    }

    /// Look up a loaded tile without touching disk or changing recency.
    pub fn memory_tile(&self, key: PeakKey<K>) -> Option<&PeakTile> {
        self.memory
            .entries
            .get(&key)
            .map(|(_, value)| value.as_ref())
    }

    /// Worker-side lookup; promotes the tile and may read it from disk.
    pub fn get(&mut self, key: PeakKey<K>) -> Option<Arc<PeakTile>> {
        let memory = self.memory.touch(key).cloned();
        let Some(disk) = &mut self.disk else {
            return memory;
        };
        match disk.get(key, memory.is_none()) {
            Ok(Some(tile)) => {
                let tile = Arc::new(tile);
                self.cache_memory(key, Arc::clone(&tile));
                Some(tile)
            }
            Ok(None) => memory,
            Err(err) => {
                self.disk_failed(err);
                memory
            }
        }
    }

    fn insert(&mut self, key: PeakKey<K>, tile: PeakTile) -> Arc<PeakTile> {
        if let Some(disk) = &mut self.disk
            && let Err(err) = disk.insert(key, &tile)
        {
            self.disk_failed(err);
        }
        let tile = Arc::new(tile);
        self.cache_memory(key, Arc::clone(&tile));
        tile
    }

    fn disk_failed(&mut self, err: io::Error) {
        self.disk = None;
        self.warning = Some(CacheWarning(err));
    }

    fn cache_memory(&mut self, key: PeakKey<K>, tile: Arc<PeakTile>) {
        if self.memory_capacity == 0 {
            return;
        }
        self.memory.insert(key, 0, tile);
        if self.memory.entries.len() > self.memory_capacity {
            self.memory.pop_oldest();
        }
    }
}

type Recency = (u8, u64);

struct Lru<K, V> {
    entries: HashMap<K, (Recency, V)>,
    ages: BTreeMap<Recency, K>,
    clock: u64,
}

impl<K, V> Default for Lru<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            ages: BTreeMap::new(),
            clock: 0,
        }
    }
}

impl<K: Copy + Eq + Hash, V> Lru<K, V> {
    fn touch(&mut self, key: K) -> Option<&V> {
        let (age, value) = self.entries.get_mut(&key)?;
        self.ages.remove(age);
        self.clock += 1;
        age.1 = self.clock;
        self.ages.insert(*age, key);
        Some(value)
    }

    fn insert(&mut self, key: K, group: u8, value: V) {
        self.clock += 1;
        let age = (group, self.clock);
        if let Some((old, _)) = self.entries.insert(key, (age, value)) {
            self.ages.remove(&old);
        }
        self.ages.insert(age, key);
    }

    fn pop_oldest(&mut self) -> Option<(K, V)> {
        let (_, key) = self.ages.pop_first()?;
        self.entries.remove(&key).map(|(_, value)| (key, value))
    }
}

struct Disk<K> {
    directory: PathBuf,
    capacity: usize,
    completed: Lru<PeakKey<K>, DiskTile>,
    next_slot: u64,
    levels: [bool; MAX_LEVEL as usize + 1],
}

#[derive(Clone, Copy)]
struct DiskTile {
    slot: u64,
    buckets: u16,
}

impl<K: Copy + Eq + Hash> Disk<K> {
    fn new(directory: &Path, capacity: usize) -> io::Result<Self> {
        let directory = directory.join("peaks");
        fs::create_dir(&directory)?;
        Ok(Self {
            directory,
            capacity,
            completed: Lru::default(),
            next_slot: 0,
            levels: [false; MAX_LEVEL as usize + 1],
        })
    }

    fn path(&self, level: u8, slot: u64) -> PathBuf {
        self.directory
            .join(level.to_string())
            .join(slot.to_string())
    }

    fn get(&mut self, key: PeakKey<K>, read: bool) -> io::Result<Option<PeakTile>> {
        let Some(&tile) = self.completed.touch(key) else {
            return Ok(None);
        };
        read.then(|| PeakTile::read(&self.path(key.address.level, tile.slot), tile.buckets))
            .transpose()
    }

    fn insert(&mut self, key: PeakKey<K>, tile: &PeakTile) -> io::Result<()> {
        let level = key.address.level;
        if self.capacity == 0 || self.completed.touch(key).is_some() {
            return Ok(());
        }
        let slot = if self.completed.entries.len() == self.capacity {
            if self
                .completed
                .ages
                .first_key_value()
                .is_some_and(|((old_level, _), _)| *old_level > level)
            {
                return Ok(());
            }
            let Some((old, tile)) = self.completed.pop_oldest() else {
                return Ok(());
            };
            fs::remove_file(self.path(old.address.level, tile.slot))?;
            tile.slot
        } else {
            let slot = self.next_slot;
            self.next_slot += 1;
            slot
        };
        let directory = self.directory.join(level.to_string());
        if !self.levels[usize::from(level)] {
            fs::create_dir_all(&directory)?;
            self.levels[usize::from(level)] = true;
        }
        tile.write(&directory.join(slot.to_string()))?;
        self.completed.insert(
            key,
            level,
            DiskTile {
                slot,
                buckets: tile.len,
            },
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BuildStep {
    /// At most one base tile was processed; callers may yield before requesting another step.
    Progress,
    /// Both the sequential pass and the current demand are complete; new demand can still be added.
    Complete,
    /// No incomplete base tile was inserted. The work may be resumed with a fresh flag.
    Cancelled,
}

pub struct PeakBuilder<K, R = File> {
    source: WavReader<R>,
    source_id: K,
    fingerprint: u64,
    base_tile_count: u64,
    next_base_tile: u64,
    levels: Vec<Level>,
    demand: VecDeque<TileAddress>,
    priority: Option<Box<PriorityTile>>,
    samples: [f32; BATCH_FRAMES * 2],
}

#[derive(Default)]
struct Level {
    tile: PeakTile,
    tile_index: u64,
    pending: Option<Peak>,
}

struct PriorityTile {
    address: TileAddress,
    next_base_tile: u64,
    end_base_tile: u64,
    tile: PeakTile,
    current: Option<(u64, Peak)>,
}

impl<K: Copy + Eq + Hash, R: Read + Seek> PeakBuilder<K, R> {
    pub fn new(source_id: K, fingerprint: u64, source: WavReader<R>) -> Self {
        let frames = source.info().frame_count;
        let mut bins = frames.div_ceil(BASE_BUCKET_FRAMES);
        let mut levels = Vec::new();
        while bins > 1 && levels.len() < usize::from(MAX_LEVEL) {
            bins = bins.div_ceil(2);
            levels.push(Level::default());
        }
        Self {
            source,
            source_id,
            fingerprint,
            base_tile_count: frames.div_ceil(BASE_TILE_FRAMES),
            next_base_tile: 0,
            levels,
            demand: VecDeque::new(),
            priority: None,
            samples: [0.0; BATCH_FRAMES * 2],
        }
    }

    pub fn max_level(&self) -> u8 {
        self.levels.len() as u8
    }

    /// Replaces obsolete demand. Tiles are handled in the order supplied, before sequential work.
    pub fn prioritize(&mut self, demand: impl IntoIterator<Item = TileAddress>) {
        self.demand.clear();
        let base_tiles = self.base_tile_count;
        let max_level = self.max_level();
        self.demand.extend(demand.into_iter().filter(|address| {
            address.level <= max_level && address.tile_index <= (base_tiles - 1) >> address.level
        }));
        if self
            .priority
            .as_ref()
            .is_some_and(|job| Some(&job.address) != self.demand.front())
        {
            self.priority = None;
        }
        if self.priority.is_some() {
            self.demand.pop_front();
        }
    }

    pub fn step(
        &mut self,
        cache: &mut PeakCache<K>,
        cancelled: &AtomicBool,
    ) -> Result<BuildStep, WavError> {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(BuildStep::Cancelled);
        }
        while self.priority.is_none() {
            let Some(address) = self.demand.pop_front() else {
                break;
            };
            if cache.get(self.key(address)).is_none() {
                let first = address.tile_index << address.level;
                self.priority = Some(Box::new(PriorityTile {
                    address,
                    next_base_tile: first,
                    end_base_tile: (first + (1 << address.level)).min(self.base_tile_count),
                    tile: PeakTile::default(),
                    current: None,
                }));
            }
        }
        if let Some(mut job) = self.priority.take() {
            let result = self.priority_step(&mut job, cache, cancelled);
            return match result {
                Ok(true) => {
                    if job.address.level != 0 {
                        if let Some((_, peak)) = job.current {
                            job.tile.push(peak);
                        }
                        cache.insert(self.key(job.address), job.tile);
                    }
                    Ok(BuildStep::Progress)
                }
                Ok(false) => {
                    self.priority = Some(job);
                    Ok(if cancelled.load(Ordering::Relaxed) {
                        BuildStep::Cancelled
                    } else {
                        BuildStep::Progress
                    })
                }
                Err(err) => {
                    self.priority = Some(job);
                    Err(err)
                }
            };
        }
        if self.next_base_tile == self.base_tile_count {
            return Ok(BuildStep::Complete);
        }
        let Some(tile) = self.base_tile(self.next_base_tile, cache, cancelled)? else {
            return Ok(BuildStep::Cancelled);
        };
        let source_id = self.source_id;
        let fingerprint = self.fingerprint;
        let mut publish = |level, tile_index, tile| {
            cache.insert(
                PeakKey {
                    source_id,
                    fingerprint,
                    address: TileAddress { level, tile_index },
                },
                tile,
            );
        };
        for &peak in tile.peaks() {
            feed(&mut self.levels, 1, peak, &mut publish);
        }
        self.next_base_tile += 1;
        if self.next_base_tile == self.base_tile_count {
            for index in 0..self.levels.len() {
                let (finished, remaining) = self.levels.split_at_mut(index + 1);
                let level = &mut finished[index];
                let number = (index + 1) as u8;
                if let Some(peak) = level.pending.take() {
                    level.tile.push(peak);
                    feed(remaining, number + 1, peak, &mut publish);
                }
                if level.tile.len != 0 {
                    publish(number, level.tile_index, mem::take(&mut level.tile));
                }
            }
        }
        Ok(BuildStep::Progress)
    }

    fn key(&self, address: TileAddress) -> PeakKey<K> {
        PeakKey {
            source_id: self.source_id,
            fingerprint: self.fingerprint,
            address,
        }
    }

    fn priority_step(
        &mut self,
        job: &mut PriorityTile,
        cache: &mut PeakCache<K>,
        cancelled: &AtomicBool,
    ) -> Result<bool, WavError> {
        let Some(tile) = self.base_tile(job.next_base_tile, cache, cancelled)? else {
            return Ok(false);
        };
        if job.address.level != 0 {
            let bin_offset = (job.next_base_tile as u128) * TILE_BUCKETS as u128;
            for (index, &peak) in tile.peaks().iter().enumerate() {
                let bucket = ((bin_offset + index as u128) >> job.address.level) as u64;
                job.current = Some(match job.current {
                    Some((current_bucket, current)) if current_bucket == bucket => {
                        (bucket, current.merge(peak))
                    }
                    Some((_, current)) => {
                        job.tile.push(current);
                        (bucket, peak)
                    }
                    None => (bucket, peak),
                });
            }
        }
        job.next_base_tile += 1;
        Ok(job.next_base_tile == job.end_base_tile)
    }

    fn base_tile(
        &mut self,
        tile_index: u64,
        cache: &mut PeakCache<K>,
        cancelled: &AtomicBool,
    ) -> Result<Option<Arc<PeakTile>>, WavError> {
        let key = self.key(TileAddress {
            level: 0,
            tile_index,
        });
        if let Some(tile) = cache.get(key) {
            return Ok(Some(tile));
        }
        let mut tile = PeakTile::default();
        let mut frame = tile_index * BASE_TILE_FRAMES;
        let end = self
            .source
            .info()
            .frame_count
            .min(frame.saturating_add(BASE_TILE_FRAMES));
        let channels = usize::from(self.source.info().channels);
        while frame < end {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let frames = (end - frame).min(BATCH_FRAMES as u64) as usize;
            let samples = &mut self.samples[..frames * channels];
            self.source.read_at(frame, samples)?;
            for bucket in samples.chunks(BASE_BUCKET_FRAMES as usize * channels) {
                let mut peak = Peak {
                    min: bucket[0],
                    max: bucket[0],
                };
                for &sample in &bucket[1..] {
                    peak.min = peak.min.min(sample);
                    peak.max = peak.max.max(sample);
                }
                tile.push(peak);
            }
            frame += frames as u64;
        }
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        Ok(Some(cache.insert(key, tile)))
    }
}

fn feed(
    levels: &mut [Level],
    mut number: u8,
    mut peak: Peak,
    publish: &mut impl FnMut(u8, u64, PeakTile),
) {
    for level in levels {
        let Some(previous) = level.pending.take() else {
            level.pending = Some(peak);
            break;
        };
        peak = previous.merge(peak);
        level.tile.push(peak);
        if level.tile.is_full() {
            publish(number, level.tile_index, mem::take(&mut level.tile));
            level.tile_index += 1;
        }
        number += 1;
    }
}

#[cfg(test)]
mod tests;
