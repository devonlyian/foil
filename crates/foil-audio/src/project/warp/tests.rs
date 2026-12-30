use std::{
    cell::Cell,
    f64::consts::TAU,
    sync::{Arc, Mutex},
};

use foil_project::{
    session::timing::{AudioAnchor, AudioPlacement, AudioTempo, FileTiming},
    time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition},
};

use super::*;

const RATE_HZ: u32 = 48_000;

/// Frames of an original, recording every range that was read.
struct Original {
    frames: Vec<[f32; 2]>,
    reads: Arc<Mutex<Vec<Range<u64>>>>,
}

impl SourceReader for Original {
    fn read_at(&mut self, first: u64, out: &mut [[f32; 2]]) -> Result<usize, SourceError> {
        let count = out
            .len()
            .min(self.frames.len().saturating_sub(first as usize));
        out[..count].copy_from_slice(&self.frames[first as usize..][..count]);
        self.reads
            .lock()
            .map_err(|_| "source trace poisoned")?
            .push(first..first + count as u64);
        Ok(count)
    }

    fn read_cancellable(
        &mut self,
        first: u64,
        out: &mut [[f32; 2]],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<usize>, SourceError> {
        if cancelled() {
            return Ok(None);
        }
        self.read_at(first, out).map(Some)
    }
}

fn time(frames: u64) -> Time {
    Time::from_frames(frames, RATE_HZ).unwrap()
}

/// A 440 Hz tone whose right channel is the inverse of the left.
fn tone(frame: u64) -> [f32; 2] {
    let value = (TAU * 440. * frame as f64 / f64::from(RATE_HZ)).sin() as f32 * 0.5;
    [value, -value]
}

fn map(points: &[(u64, f64)]) -> TempoMap {
    TempoMap::new(
        points
            .iter()
            .map(|&(pulse, bpm)| {
                TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold)
            })
            .collect(),
        vec![MeterChange::new(1, 4, 4).unwrap()],
    )
    .unwrap()
}

/// A 120 BPM file stretched onto `song`, placed at the song start.
fn stretched(frames: u64, song: &TempoMap) -> AudioWarp {
    let placement = AudioPlacement::new(
        time(0)..time(frames),
        AudioAnchor::Time(time(0)),
        None,
        1_000_000,
    )
    .unwrap();
    let file = FileTiming::Constant(TempoRate::from_bpm(120.).unwrap());
    AudioWarp::new(&placement, AudioTempo::Stretch, Some(&file), song).unwrap()
}

fn open(
    frames: Vec<[f32; 2]>,
    warp: AudioWarp,
    source: Range<Time>,
) -> (WarpReader, Arc<Mutex<Vec<Range<u64>>>>) {
    let reads = Arc::new(Mutex::new(Vec::new()));
    let original = Original {
        frames,
        reads: Arc::clone(&reads),
    };
    let reader = WarpReader::new(Box::new(original), warp, 2, RATE_HZ, source).unwrap();
    (reader, reads)
}

fn read_all(reader: &mut WarpReader, block: usize) -> Vec<[f32; 2]> {
    let mut all = Vec::new();
    let mut buffer = vec![[0.; 2]; block];
    loop {
        let count = reader.read_at(all.len() as u64, &mut buffer).unwrap();
        all.extend_from_slice(&buffer[..count]);
        if count < block {
            return all;
        }
    }
}

/// Frequency from the first and last rising zero crossings of the left channel.
fn frequency(frames: &[[f32; 2]]) -> f64 {
    let crossings: Vec<f64> = frames
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0][0] < 0. && pair[1][0] >= 0.)
        .map(|(at, pair)| at as f64 + f64::from(-pair[0][0] / (pair[1][0] - pair[0][0])))
        .collect();
    (crossings.len() - 1) as f64 * f64::from(RATE_HZ)
        / (crossings[crossings.len() - 1] - crossings[0])
}

fn rms(frames: &[[f32; 2]]) -> f64 {
    (frames
        .iter()
        .map(|frame| f64::from(frame[0]).powi(2))
        .sum::<f64>()
        / frames.len() as f64)
        .sqrt()
}

#[test]
fn tempo_map_stretch_keeps_pitch_length_and_channel_phase() {
    let frames = 4 * u64::from(RATE_HZ);
    for (bpm, length) in [(150., 153_600), (60., 384_000)] {
        let (mut reader, _) = open(
            (0..frames).map(tone).collect(),
            stretched(frames, &map(&[(0, bpm)])),
            time(0)..time(frames),
        );
        let out = read_all(&mut reader, 2048);
        assert_eq!(out.len(), length);
        // Spans the joins between the one-second tiles.
        let middle = &out[24_000..length - 24_000];
        assert!(
            (frequency(middle) - 440.).abs() < 2.,
            "{}",
            frequency(middle)
        );
        assert!(
            middle
                .iter()
                .all(|[left, right]| (left + right).abs() < 0.02)
        );
        // No dropout or click at any join.
        let dips: Vec<_> = middle
            .chunks(480)
            .enumerate()
            .filter_map(|(i, chunk)| {
                let level = rms(chunk);
                (level <= 0.2).then_some((24_000 + i * 480, level))
            })
            .collect();
        assert!(dips.is_empty(), "{bpm} BPM: {dips:?}");
        assert!(
            middle
                .windows(2)
                .all(|pair| (pair[1][0] - pair[0][0]).abs() < 0.08)
        );
    }
}

#[test]
fn tempo_map_tiles_do_not_depend_on_read_order_or_block_size() {
    let frames = 4 * u64::from(RATE_HZ);
    // Two quarters at 120 BPM, then 60 BPM: the change falls inside the file.
    let song = map(&[(0, 120.), (1920, 60.)]);
    let original: Vec<_> = (0..frames).map(tone).collect();
    let warp = stretched(frames, &song);
    let (mut reader, _) = open(original.clone(), warp.clone(), time(0)..time(frames));
    let whole = read_all(&mut reader, 4096);
    assert_eq!(whole.len(), 7 * RATE_HZ as usize);

    let (mut seeking, _) = open(original, warp, time(0)..time(frames));
    let mut block = [[0.; 2]; 997];
    // Cold seek, backwards, a tile join, a repeated loop and the last partial block.
    for first in [200_000, 1_000, 47_500, 95_900, 47_500, 47_500, 335_500] {
        let count = seeking.read_at(first as u64, &mut block).unwrap();
        assert_eq!(count, block.len().min(whole.len() - first));
        assert_eq!(block[..count], whole[first..first + count], "at {first}");
    }
}

#[test]
fn tempo_map_reads_stay_inside_the_take_and_pad_with_silence() {
    let take = 48_000..96_000_u64;
    // Loud everywhere except the take.
    let original: Vec<_> = (0..144_000)
        .map(|frame| {
            if take.contains(&frame) {
                [0.; 2]
            } else {
                [1.; 2]
            }
        })
        .collect();
    let source = time(take.start)..time(take.end);
    let placement =
        AudioPlacement::new(source.clone(), AudioAnchor::Time(time(0)), None, 500_000).unwrap();
    let warp = AudioWarp::new(&placement, AudioTempo::Fixed, None, &map(&[(0, 120.)])).unwrap();
    let (mut reader, reads) = open(original, warp, source);
    let out = read_all(&mut reader, 2048);
    assert_eq!(out.len(), 96_000);
    assert!(out.iter().flatten().all(|sample| sample.abs() < 1e-6));
    let reads = reads.lock().unwrap();
    assert!(!reads.is_empty());
    assert!(
        reads
            .iter()
            .all(|read| read.start >= take.start && read.end <= take.end)
    );
}

#[test]
fn tempo_map_short_read_does_not_invent_a_missing_last_sample() {
    let frames = 48_000;
    let warp = stretched(frames, &map(&[(0, 150.)]));
    let (mut reader, _) = open(
        vec![[0.; 2]; frames as usize - 1],
        warp,
        time(0)..time(frames),
    );
    let mut out = [[0.; 2]; 256];
    let error = reader.read_at(0, &mut out).unwrap_err();
    assert!(error.to_string().contains("ended before"));
}

#[test]
fn tempo_map_virtual_origin_precedes_the_song_start() {
    let frames = 2 * u64::from(RATE_HZ);
    // Silent until the second second, where the placed event begins.
    let original = (0..frames)
        .map(|frame| {
            if frame < u64::from(RATE_HZ) {
                [0.; 2]
            } else {
                tone(frame)
            }
        })
        .collect();
    let placement = AudioPlacement::new(
        time(48_000)..time(frames),
        AudioAnchor::Time(time(0)),
        None,
        2_000_000,
    )
    .unwrap();
    let warp = AudioWarp::new(&placement, AudioTempo::Fixed, None, &map(&[(0, 120.)])).unwrap();
    let (mut reader, _) = open(original, warp, time(0)..time(frames));
    let out = read_all(&mut reader, 1024);
    // The file start maps half a second before the song, so the event starts at frame 24000.
    assert_eq!(out.len(), 48_000);
    assert!(rms(&out[..19_000]) < 0.02);
    assert!(rms(&out[28_000..44_000]) > 0.2);
}

#[test]
fn tempo_map_cancelled_tile_is_rendered_again() {
    let frames = 3 * u64::from(RATE_HZ);
    let warp = stretched(frames, &map(&[(0, 150.)]));
    let original: Vec<_> = (0..frames).map(tone).collect();
    let (mut reader, _) = open(original.clone(), warp.clone(), time(0)..time(frames));
    let (mut fresh, _) = open(original, warp, time(0)..time(frames));
    let mut out = [[0.; 2]; 512];
    let mut expected = [[0.; 2]; 512];
    reader.read_at(0, &mut out).unwrap();

    // Cancels partway through the next tile, after its predecessor state was reused.
    let polls = Cell::new(0);
    let cancelled = || {
        polls.set(polls.get() + 1);
        polls.get() > 20
    };
    assert_eq!(
        reader
            .read_cancellable(60_000, &mut out, &cancelled)
            .unwrap(),
        None
    );
    for first in [60_000, 0] {
        reader.read_at(first, &mut out).unwrap();
        fresh.read_at(first, &mut expected).unwrap();
        assert_eq!(out, expected);
    }
}
