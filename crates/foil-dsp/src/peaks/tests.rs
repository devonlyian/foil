use std::{
    cell::Cell,
    io::{Cursor, SeekFrom},
    rc::Rc,
};

use super::*;
use crate::test_wav::{VirtualRf64, float_wave};

fn address(level: u8, tile_index: u64) -> TileAddress {
    TileAddress { level, tile_index }
}

fn key(level: u8, tile_index: u64) -> PeakKey<u64> {
    PeakKey {
        source_id: 5,
        fingerprint: 76,
        address: address(level, tile_index),
    }
}

fn builder() -> PeakBuilder<u64, Cursor<Vec<u8>>> {
    let frames = BASE_TILE_FRAMES * 2 + 9;
    let wave = float_wave(
        44_100,
        2,
        (0..frames).flat_map(|frame| {
            if frame == BASE_TILE_FRAMES - 1 {
                [0.8, -1.5]
            } else if frame == BASE_TILE_FRAMES {
                [1.25, -0.6]
            } else if frame >= BASE_TILE_FRAMES * 2 {
                [0.2, 0.75]
            } else {
                [0.0, 0.0]
            }
        }),
    );
    PeakBuilder::new(5, 76, WavReader::from_reader(wave).unwrap())
}

fn limits(tiles: usize) -> usize {
    tiles * (mem::size_of::<PeakTile>() + 2 * mem::size_of::<usize>())
}

#[test]
fn aggregates_signed_peaks_across_tile_boundaries() {
    let mut builder = builder();
    let mut cache = PeakCache::new(None);
    let flag = AtomicBool::new(false);
    for _ in 0..3 {
        assert_eq!(
            builder.step(&mut cache, &flag).unwrap(),
            BuildStep::Progress
        );
    }
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Complete
    );
    let from = BASE_TILE_FRAMES - 1;
    let to = BASE_TILE_FRAMES + 1;
    for level in [0, 1] {
        let found = aggregate_range(level, from..to, |tile_index| {
            cache.memory_tile(key(level, tile_index))
        });
        assert_eq!(
            found,
            Some(Peak {
                min: -1.5,
                max: 1.25
            })
        );
    }
    assert_eq!(
        aggregate_range(0, 0..50, |tile_index| cache.memory_tile(key(0, tile_index))),
        Some(Peak { min: 0.0, max: 0.0 })
    );
    assert_eq!(
        aggregate_range(0, frames_beyond_source(), |tile_index| cache
            .memory_tile(key(0, tile_index))),
        None
    );
    assert_eq!(level_for_frames_per_pixel(0.0), 0);
    assert_eq!(level_for_frames_per_pixel(511.99), 0);
    assert_eq!(level_for_frames_per_pixel(512.0), 1);
    assert_eq!(level_for_frames_per_pixel(4095.99), 3);
}

fn frames_beyond_source() -> Range<u64> {
    BASE_TILE_FRAMES * 3..BASE_TILE_FRAMES * 4
}

#[test]
fn visible_upper_tile_preempts_background_build_with_bounded_reads_and_scratch() {
    const TAIL_FRAMES: usize = 9;
    const FRAME_BYTES: usize = mem::size_of::<[i32; 2]>();
    let sample_rate_hz = 96_000;
    let tile_index = (7_200 * u64::from(sample_rate_hz)).div_ceil(2 * BASE_TILE_FRAMES);
    let frames = (2 * tile_index + 1) * BASE_TILE_FRAMES + TAIL_FRAMES as u64;
    let patch = [1_i32 << 30, -(1_i32 << 30)]
        .into_iter()
        .flat_map(i32::to_le_bytes)
        .collect();
    let source = VirtualRf64::pcm(sample_rate_hz, 2, 32, frames, frames - 1, patch);
    let read_bytes = Rc::clone(&source.read_bytes);
    let wav = WavReader::from_reader(source).unwrap();
    let header_bytes = wav.info().data_offset_bytes;
    let mut builder = PeakBuilder::new(5, 76, wav);
    assert!(read_bytes.replace(0) as u64 <= header_bytes);

    let mut cache = PeakCache::new(None);
    let flag = AtomicBool::new(false);
    let base_tile_bytes = BASE_TILE_FRAMES as usize * FRAME_BYTES;
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Progress
    );
    assert_eq!(read_bytes.replace(0), base_tile_bytes);
    assert!(cache.memory_tile(key(0, 0)).is_some());

    builder.prioritize([address(1, tile_index)]);
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Progress
    );
    assert_eq!(read_bytes.replace(0), base_tile_bytes);
    assert!(cache.memory_tile(key(1, tile_index)).is_none());

    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Progress
    );
    assert_eq!(read_bytes.replace(0), TAIL_FRAMES * FRAME_BYTES);
    assert!(cache.memory_tile(key(0, 1)).is_none());
    let visible = cache.memory_tile(key(1, tile_index)).unwrap().peaks();
    assert_eq!(visible.len(), TILE_BUCKETS / 2 + 1);
    assert_eq!(
        visible.last(),
        Some(&Peak {
            min: -0.5,
            max: 0.5,
        })
    );

    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Progress
    );
    assert_eq!(read_bytes.get(), base_tile_bytes);
    assert!(cache.memory_tile(key(0, 1)).is_some());

    // Bound the decoded batch and the allocated pyramid accumulators on a multi-hour source.
    assert!(mem::size_of_val(&builder.samples[..]) <= 16 * 1024);
    assert!(builder.levels.capacity() * mem::size_of::<Level>() <= 512 * 1024);
}

#[test]
fn evicting_base_tiles_does_not_lose_in_progress_upper_levels() {
    let mut builder = builder();
    let mut cache = PeakCache::with_limits(None, limits(1), 0);
    let flag = AtomicBool::new(false);
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Progress
    );
    assert!(cache.memory_tile(key(0, 0)).is_some());
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Progress
    );
    assert!(cache.memory_tile(key(0, 0)).is_none());
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Progress
    );
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Complete
    );
    let top = cache.memory_tile(key(builder.max_level(), 0)).unwrap();
    assert_eq!(
        top.peaks(),
        &[Peak {
            min: -1.5,
            max: 1.25
        }]
    );
    builder.prioritize([address(0, 2)]);
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Progress
    );
    let tail = cache.memory_tile(key(0, 2)).unwrap();
    assert_eq!(
        tail.peaks(),
        &[Peak {
            min: 0.2,
            max: 0.75
        }]
    );
}

struct CancelAfterRead<'a> {
    inner: Cursor<Vec<u8>>,
    cancel: &'a AtomicBool,
    data_bytes_read: &'a Cell<usize>,
}

impl Read for CancelAfterRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let reading_data = self.inner.position() >= 44;
        let count = self.inner.read(buf)?;
        if reading_data {
            self.data_bytes_read.set(self.data_bytes_read.get() + count);
            self.cancel.store(true, Ordering::Relaxed);
        }
        Ok(count)
    }
}

impl Seek for CancelAfterRead<'_> {
    fn seek(&mut self, offset: SeekFrom) -> io::Result<u64> {
        self.inner.seek(offset)
    }
}

#[test]
fn cancellation_never_publishes_a_partial_tile() {
    let flag = AtomicBool::new(false);
    let data_bytes_read = Cell::new(0);
    let source = CancelAfterRead {
        inner: float_wave(48_000, 1, std::iter::repeat_n(0.5, 4096)),
        cancel: &flag,
        data_bytes_read: &data_bytes_read,
    };
    let mut builder = PeakBuilder::new(5, 76, WavReader::from_reader(source).unwrap());
    let mut cache = PeakCache::new(None);
    builder.prioritize([address(0, 0)]);
    assert_eq!(
        builder.step(&mut cache, &flag).unwrap(),
        BuildStep::Cancelled
    );
    assert!(cache.memory_tile(key(0, 0)).is_none());
    assert_eq!(data_bytes_read.get(), BATCH_FRAMES * 4);
    assert_eq!(
        builder.step(&mut cache, &AtomicBool::new(false)).unwrap(),
        BuildStep::Progress
    );
    let tile = cache.memory_tile(key(0, 0)).unwrap();
    assert_eq!(tile.peaks(), &[Peak { min: 0.5, max: 0.5 }; 16]);
}

fn one_peak(value: f32) -> PeakTile {
    let mut tile = PeakTile::default();
    tile.push(Peak {
        min: value,
        max: value,
    });
    tile
}

#[test]
fn memory_cache_stays_within_its_byte_budget_under_churn() {
    let mut cache = PeakCache::with_limits(None, limits(3) - 1, 0);
    let hot = key(1, 0);
    cache.insert(hot, one_peak(0.1));
    cache.insert(key(0, 0), one_peak(0.2));

    for tile_index in 1..=8 {
        assert!(cache.get(hot).is_some());
        let incoming = key(0, tile_index);
        cache.insert(incoming, one_peak(0.3));

        assert_eq!(cache.memory.entries.len(), 2);
        assert_eq!(cache.memory.ages.len(), 2);
        assert!(cache.memory_tile(hot).is_some());
        assert!(cache.memory_tile(incoming).is_some());
        assert!(cache.memory_tile(key(0, tile_index - 1)).is_none());
    }
}

#[test]
fn cache_promotes_hits_and_reuses_the_oldest_lower_level_slot() {
    let dir = tempfile::tempdir().unwrap();
    let mut cache = PeakCache::with_limits(Some(dir.path()), limits(1), 4 * RECORD_BYTES - 1);
    cache.insert(key(0, 0), one_peak(0.1));
    cache.insert(key(1, 0), one_peak(0.2));
    cache.insert(key(0, 1), one_peak(0.3));
    assert!(cache.memory_tile(key(0, 0)).is_none());
    assert_eq!(cache.get(key(0, 0)).unwrap().peaks()[0].max, 0.1);
    assert!(cache.memory_tile(key(0, 0)).is_some());
    cache.insert(key(1, 1), one_peak(0.4));
    assert!(cache.get(key(0, 1)).is_none());
    assert!(cache.get(key(0, 0)).is_some());

    let root = dir.path().join("peaks");
    for tile_index in 1..=8 {
        cache.insert(key(0, tile_index), one_peak(0.5));
        assert!(cache.get(key(0, tile_index - 1)).is_none());
        let records = [0, 1]
            .into_iter()
            .flat_map(|level| fs::read_dir(root.join(level.to_string())).unwrap());
        assert_eq!(
            records
                .map(|file| file.unwrap().metadata().unwrap().len())
                .sum::<u64>(),
            3 * RECORD_BYTES as u64
        );
    }
    assert_eq!(cache.get(key(1, 0)).unwrap().peaks()[0].max, 0.2);
    assert_eq!(cache.get(key(1, 1)).unwrap().peaks()[0].max, 0.4);
    assert_eq!(cache.get(key(0, 8)).unwrap().peaks()[0].max, 0.5);
    assert!(cache.take_warning().is_none());
}

#[test]
fn disk_initialization_and_write_failures_do_not_stop_memory_caching() {
    let not_a_dir = tempfile::NamedTempFile::new().unwrap();
    let mut cache = PeakCache::new(Some(not_a_dir.path()));
    assert!(cache.take_warning().is_some());
    cache.insert(key(1, 0), one_peak(0.7));
    assert_eq!(cache.get(key(1, 0)).unwrap().peaks()[0].min, 0.7);
    let dir = tempfile::tempdir().unwrap();
    let mut cache = PeakCache::new(Some(dir.path()));
    fs::write(dir.path().join("peaks/0"), b"not a directory").unwrap();
    let mut builder = builder();
    assert_eq!(
        builder.step(&mut cache, &AtomicBool::new(false)).unwrap(),
        BuildStep::Progress
    );
    assert!(cache.take_warning().is_some());
    assert_eq!(
        cache.memory_tile(key(0, 0)).unwrap().peaks().last(),
        Some(&Peak {
            min: -1.5,
            max: 0.8
        })
    );
    assert!(cache.take_warning().is_none());
}
