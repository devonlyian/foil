use std::{cell::Cell, f32::consts::TAU, io::Write, path::Path};

use foil_dsp::wav::RecordingWriter;

use super::*;
use foil_project::session::{
    live::{LiveMedia, LiveSet},
    storage::live::LiveFile,
};

const RATE: u32 = 44_100;

fn write_wav(path: &Path, rate_hz: u32, channels: u16, samples: &[f32]) {
    let mut writer = RecordingWriter::new(File::create(path).unwrap(), rate_hz, channels).unwrap();
    writer.write_interleaved(samples).unwrap();
    writer.finish().unwrap();
}

/// Mono C major triad.
fn chord(seconds: u32) -> Vec<f32> {
    (0..seconds * RATE)
        .map(|frame| {
            let time = frame as f32 / RATE as f32;
            [261.63, 329.63, 392.]
                .iter()
                .map(|hz| 0.2 * (TAU * hz * time).sin())
                .sum()
        })
        .collect()
}

fn open(path: &Path) -> File {
    File::open(path).unwrap()
}

fn song(info: &BackingInfo, digest: u8, semitones: i8) -> LiveSong {
    song_of(info, MediaDigest([digest; 32]), semitones)
}

fn song_of(info: &BackingInfo, digest: MediaDigest, semitones: i8) -> LiveSong {
    let media = LiveMedia::new(
        digest,
        info.kind,
        info.rate_hz,
        info.frames,
        info.analysis.clone(),
    )
    .unwrap();
    LiveSong::new("Song", media)
        .unwrap()
        .with_semitones(semitones)
        .unwrap()
}

fn frames_of(backing: &PreparedBacking) -> Vec<[f32; 2]> {
    let mut wav = WavReader::from_reader(backing.file().unwrap()).unwrap();
    assert_eq!(wav.info().channels, 2);
    assert_eq!(wav.info().sample_rate_hz, backing.rate_hz);
    assert_eq!(wav.info().frame_count, backing.frames);
    let mut samples = vec![0.; backing.frames as usize * 2];
    wav.read_at(0, &mut samples).unwrap();
    samples.as_chunks::<2>().0.to_vec()
}

#[test]
fn a_mono_file_is_measured_at_its_own_rate_and_rendered_as_stereo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chord.wav");
    let samples = chord(3);
    write_wav(&path, RATE, 1, &samples);
    let info = analyze(open(&path), &|| false).unwrap();
    assert_eq!(
        (info.kind, info.rate_hz, info.frames),
        (MediaKind::Wav, RATE, samples.len() as u64)
    );
    assert_eq!(
        info.analysis.key,
        Some(SongKey {
            root: 0,
            mode: live::KeyMode::Major,
            estimated: true,
        })
    );
    assert!(!info.peaks.is_empty() && info.peaks.len() as u64 <= PEAK_BUCKETS);
    let loudest = info.peaks.iter().map(|peak| peak.max).fold(0., f32::max);
    assert!((0.4..0.65).contains(&loudest), "{loudest}");

    let same = prepare_backing(open(&path), &song(&info, 1, 0), RATE, &|| false).unwrap();
    assert!(
        frames_of(&same)
            .iter()
            .copied()
            .eq(samples.iter().map(|&sample| [sample; 2]))
    );

    let shifted = prepare_backing(open(&path), &song(&info, 1, -6), 48_000, &|| false).unwrap();
    assert_eq!(shifted.frames, 3 * 48_000);
    assert_eq!(frames_of(&shifted).len(), 3 * 48_000);
}

/// A new bundle holding a copy of the WAV file at `path`, whose handles come out verified.
fn bundle(dir: &Path, path: &Path) -> (LiveFile, MediaDigest) {
    let set = LiveSet::new("Set").unwrap();
    let file = LiveFile::create(&dir.join("Set"), &set).unwrap();
    let staged = file.stage_media(path, &|| false).unwrap();
    let digest = staged.digest();
    staged.publish(MediaKind::Wav).unwrap();
    (file, digest)
}

fn verified(file: &LiveFile, digest: MediaDigest) -> MediaFile {
    file.open_media(digest, MediaKind::Wav, &|| false).unwrap()
}

#[test]
fn an_unverified_file_cannot_stand_in_for_the_copy_in_the_set() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("set.wav");
    let other = dir.path().join("other.wav");
    let samples = vec![0.25; RATE as usize];
    write_wav(&path, RATE, 1, &samples);
    // The same format and length, other audio.
    write_wav(&other, RATE, 1, &vec![-0.5; RATE as usize]);
    let info = analyze(open(&path), &|| false).unwrap();
    let (file, digest) = bundle(dir.path(), &path);
    let song = song_of(&info, digest, 0);
    let prepare = |source: MediaFile| prepare_backing(source, &song, RATE, &|| false).unwrap();
    let left = |backing: &PreparedBacking| frames_of(backing)[0][0];

    let first = prepare(open(&other).into());
    let set = prepare(verified(&file, digest));
    let later = prepare(open(&other).into());
    assert_eq!((left(&first), left(&set), left(&later)), (-0.5, 0.25, -0.5));
}

#[test]
fn a_verified_file_is_only_prepared_for_its_own_song() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("set.wav");
    write_wav(&path, RATE, 1, &vec![0.125; RATE as usize]);
    let info = analyze(open(&path), &|| false).unwrap();
    let (file, digest) = bundle(dir.path(), &path);
    // The render of the named song is cached, yet the handle holds another file.
    let named = dir.path().join("named.wav");
    write_wav(&named, RATE, 1, &vec![0.375; RATE as usize]);
    let staged = file.stage_media(&named, &|| false).unwrap();
    let other = staged.digest();
    staged.publish(MediaKind::Wav).unwrap();
    let song = song_of(&info, other, 0);
    let _held = prepare_backing(verified(&file, other), &song, RATE, &|| false).unwrap();
    assert!(matches!(
        prepare_backing(verified(&file, digest), &song, RATE, &|| false),
        Err(LiveAudioError::Message(_))
    ));
}

#[test]
fn a_render_is_shared_while_in_use_and_keyed_by_transposition() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chord.wav");
    write_wav(&path, RATE, 1, &chord(1));
    let info = analyze(open(&path), &|| false).unwrap();
    let (file, digest) = bundle(dir.path(), &path);
    let prepare = |semitones| {
        let song = song_of(&info, digest, semitones);
        prepare_backing(verified(&file, digest), &song, RATE, &|| false).unwrap()
    };
    let first = prepare(0);
    let again = prepare(0);
    let other = prepare(2);
    assert!(Arc::ptr_eq(&first.pcm, &again.pcm));
    assert!(!Arc::ptr_eq(&first.pcm, &other.pcm));
    assert_ne!(first.song(), again.song());

    let copy = first.pcm.path.to_path_buf();
    drop((first, again));
    assert!(!copy.exists());
}

#[test]
fn compressed_files_are_recognised_by_content() {
    let dir = tempfile::tempdir().unwrap();
    for (bytes, kind, digest) in [
        (
            &include_bytes!("../../../../foil-dsp/src/decode/tone.mp3")[..],
            MediaKind::Mp3,
            3,
        ),
        (
            &include_bytes!("../../../../foil-dsp/src/decode/tone.flac")[..],
            MediaKind::Flac,
            4,
        ),
    ] {
        // The extension says nothing.
        let path = dir.path().join("track.wav");
        File::create(&path).unwrap().write_all(bytes).unwrap();
        let info = analyze(open(&path), &|| false).unwrap();
        assert_eq!((info.kind, info.rate_hz), (kind, RATE));
        assert!(info.frames.abs_diff(u64::from(RATE)) <= 1_152);
        let backing =
            prepare_backing(open(&path), &song(&info, digest, 0), RATE, &|| false).unwrap();
        assert_eq!(backing.frames, info.frames);
    }
}

#[test]
fn a_file_that_differs_from_the_set_is_not_prepared() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chord.wav");
    write_wav(&path, RATE, 1, &chord(2));
    let info = analyze(open(&path), &|| false).unwrap();
    write_wav(&path, RATE, 1, &chord(1));
    assert!(matches!(
        prepare_backing(open(&path), &song(&info, 5, 0), RATE, &|| false),
        Err(LiveAudioError::Message(_))
    ));
}

#[test]
fn work_stops_when_cancelled_between_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chord.wav");
    write_wav(&path, RATE, 1, &chord(2));
    let info = analyze(open(&path), &|| false).unwrap();
    let calls = Cell::new(0);
    let cancel = || {
        calls.set(calls.get() + 1);
        calls.get() > 4
    };
    assert!(matches!(
        analyze(open(&path), &cancel),
        Err(LiveAudioError::Cancelled)
    ));
    calls.set(0);
    assert!(matches!(
        prepare_backing(open(&path), &song(&info, 6, 3), RATE, &cancel),
        Err(LiveAudioError::Cancelled)
    ));
}

#[test]
fn unusable_audio_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.wav");
    let refused = || {
        assert!(matches!(
            analyze(open(&path), &|| false),
            Err(LiveAudioError::Message(_))
        ));
    };

    std::fs::write(&path, b"not audio").unwrap();
    refused();

    // The last sample of a float WAV becomes NaN.
    write_wav(&path, RATE, 1, &chord(1));
    let mut bytes = std::fs::read(&path).unwrap();
    let end = bytes.len();
    bytes[end - 4..].copy_from_slice(&f32::NAN.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    refused();
}

#[test]
fn twenty_minutes_is_inclusive_at_the_source_rate() {
    let limit = MAX_MEDIA_SECONDS * u64::from(RATE);
    for frames in [limit, limit + 1] {
        let mut file = tempfile::tempfile().unwrap();
        let spec = WavSpec {
            sample_rate_hz: RATE,
            sample_format: SampleFormat::Float32,
            frame_count: frames,
        };
        // A sparse silent file exercises the actual header and length checks without a long render.
        drop(WavWriter::new_mono(&mut file, spec).unwrap());
        file.set_len(file.metadata().unwrap().len() + frames * 4)
            .unwrap();
        let source = Source::open(file, &|| false);
        if frames == limit {
            assert_eq!(source.unwrap().frames, limit);
        } else {
            assert!(matches!(source, Err(LiveAudioError::Message(_))));
        }
    }
}
