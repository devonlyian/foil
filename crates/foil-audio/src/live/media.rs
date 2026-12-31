//! Backing tracks outside the audio callback: analysis of a file, and the output-rate PCM that
//! is played, transposed to the song's key.
//!
//! Both read an open handle, so a later change of the path is never heard.

use std::{
    fs::File,
    io::{Read, Seek},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use foil_dsp::{
    beats::{BeatDetector, BeatError, BeatEstimate},
    decode::{DecodeError, decode_strict},
    key::{KeyDetector, KeyEstimate, KeyMode},
    peaks::Peak,
    resample::RateReader,
    transpose::{ALGORITHM_VERSION, PitchShift},
    wav::{SAMPLE_RATES_HZ, SampleFormat, WavReader, WavSpec, WavWriter},
};
use foil_project::{
    session::{
        live::{
            self, Analysis, BeatMap, LiveSong, MAX_MEDIA_SECONDS, MediaDigest, MediaKind, Meter,
            SongId, SongKey,
        },
        storage::live::MediaFile,
    },
    time::Time,
};
use tempfile::TempPath;

use super::LiveAudioError;

const ANALYSIS_RATE_HZ: u32 = 48_000;
const BLOCK_FRAMES: usize = 8192;
/// Most min/max pairs of a waveform.
const PEAK_BUCKETS: u64 = 4096;

/// What a backing file holds. `rate_hz` and `frames` are those of the file itself.
#[derive(Debug, Clone)]
pub struct BackingInfo {
    pub kind: MediaKind,
    pub rate_hz: u32,
    pub frames: u64,
    pub analysis: Analysis,
    /// Minimum and maximum of equally long parts of the whole track, in order.
    pub peaks: Arc<[Peak]>,
}

/// One song's backing track as stereo float PCM at the output rate, in a temporary file.
#[derive(Debug)]
pub struct PreparedBacking {
    pub frames: u64,
    pub rate_hz: u32,
    /// The waveform of the original recording, like [`BackingInfo::peaks`].
    pub peaks: Arc<[Peak]>,
    song: SongId,
    digest: MediaDigest,
    pcm: Arc<Pcm>,
}

impl PreparedBacking {
    pub fn song(&self) -> SongId {
        self.song
    }

    pub fn digest(&self) -> MediaDigest {
        self.digest
    }

    /// A handle of its own on the WAV file, at its start.
    pub(crate) fn file(&self) -> Result<File, LiveAudioError> {
        Ok(File::open(&self.pcm.path)?)
    }
}

/// Deleted with its last user.
#[derive(Debug)]
struct Pcm {
    path: TempPath,
    frames: u64,
    peaks: Arc<[Peak]>,
}

/// Everything the rendered PCM depends on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    digest: MediaDigest,
    kind: MediaKind,
    source_rate_hz: u32,
    source_frames: u64,
    rate_hz: u32,
    semitones: i8,
    algorithm: u32,
}

/// Renders of verified files that are still in use. It owns none of them, so nothing outlives the
/// songs that play it.
static CACHE: Mutex<Vec<(CacheKey, Weak<Pcm>)>> = Mutex::new(Vec::new());

/// Measures a copied backing file. Reads all of it; an analysis without a key or beats is not an
/// error.
pub fn analyze(
    file: impl Into<MediaFile>,
    cancel: &dyn Fn() -> bool,
) -> Result<BackingInfo, LiveAudioError> {
    let source = Source::open(file.into().into_file(), cancel)?;
    let (kind, rate_hz, frames) = (source.kind, source.rate_hz, source.frames);
    let duration = Time::from_frames(frames, rate_hz).map_err(message)?;
    let mut reader = RateReader::new(source.wav, ANALYSIS_RATE_HZ).map_err(message)?;
    let meter = Meter::default();
    let mut beats = BeatDetector::new(ANALYSIS_RATE_HZ, meter.numerator(), meter.denominator())
        .map_err(message)?;
    let mut key = KeyDetector::new(ANALYSIS_RATE_HZ).map_err(message)?;
    let mut waveform = Waveform::new(reader.output_frame_count());
    read_blocks(&mut reader, cancel, |block| {
        beats.push(block).map_err(message)?;
        key.push(block).map_err(message)?;
        waveform.push(block);
        Ok(())
    })?;
    let beats = match beats.finish() {
        Ok(estimate) => beat_map(meter, duration, &estimate),
        Err(BeatError::Unmeasurable | BeatError::Limit) => None,
        Err(error) => return Err(message(error)),
    };
    check(cancel)?;
    Ok(BackingInfo {
        kind,
        rate_hz,
        frames,
        analysis: Analysis {
            key: key.finish().map(song_key),
            beats,
        },
        peaks: waveform.finish(),
    })
}

/// Renders a song's backing track at `rate_hz`. A file whose bytes were verified against the
/// song's digest shares the render another holder of the same file, rate and transposition still
/// uses; an unverified file is rendered for its caller alone. Fails if the file is not what the
/// set says it is.
pub fn prepare_backing(
    file: impl Into<MediaFile>,
    song: &LiveSong,
    rate_hz: u32,
    cancel: &dyn Fn() -> bool,
) -> Result<PreparedBacking, LiveAudioError> {
    check(cancel)?;
    if !SAMPLE_RATES_HZ.contains(&rate_hz) {
        return Err(LiveAudioError::Invalid);
    }
    let media = song.media();
    let key = CacheKey {
        digest: media.digest(),
        kind: media.kind(),
        source_rate_hz: media.rate_hz(),
        source_frames: media.frames(),
        rate_hz,
        semitones: song.semitones(),
        algorithm: ALGORITHM_VERSION,
    };
    let file = file.into();
    let verified = match file.verified() {
        Some(digest) if digest != key.digest => return Err(mismatch()),
        verified => verified.is_some(),
    };
    let pcm = match verified.then(|| cached(&key)).flatten() {
        Some(pcm) => pcm,
        None => {
            let pcm = Arc::new(render(file.into_file(), &key, cancel)?);
            if verified {
                let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                cache.retain(|(_, pcm)| pcm.strong_count() > 0);
                cache.push((key, Arc::downgrade(&pcm)));
            }
            pcm
        }
    };
    Ok(PreparedBacking {
        frames: pcm.frames,
        rate_hz,
        peaks: Arc::clone(&pcm.peaks),
        song: song.id(),
        digest: key.digest,
        pcm,
    })
}

fn cached(key: &CacheKey) -> Option<Arc<Pcm>> {
    CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find_map(|(cached, pcm)| (cached == key).then(|| pcm.upgrade()).flatten())
}

fn render(file: File, key: &CacheKey, cancel: &dyn Fn() -> bool) -> Result<Pcm, LiveAudioError> {
    let source = Source::open(file, cancel)?;
    if (source.kind, source.rate_hz, source.frames)
        != (key.kind, key.source_rate_hz, key.source_frames)
    {
        return Err(mismatch());
    }
    let mut reader = RateReader::new(source.wav, key.rate_hz).map_err(message)?;
    let frames = reader.output_frame_count();
    let mut shift = PitchShift::new(key.rate_hz, key.semitones).map_err(message)?;
    let mut sink = tempfile::Builder::new()
        .prefix("foil-live-")
        .suffix(".wav")
        .tempfile()?;
    let spec = WavSpec {
        sample_rate_hz: key.rate_hz,
        sample_format: SampleFormat::Float32,
        frame_count: frames,
    };
    let mut writer = WavWriter::new(sink.as_file_mut(), spec).map_err(message)?;
    let mut waveform = Waveform::new(frames);
    let mut shifted = Vec::new();
    read_blocks(&mut reader, cancel, |block| {
        waveform.push(block);
        shifted.clear();
        shift.push(block, &mut shifted).map_err(message)?;
        writer.write_frames(&shifted).map_err(message)
    })?;
    shifted.clear();
    shift.finish(&mut shifted).map_err(message)?;
    writer.write_frames(&shifted).map_err(message)?;
    writer.finish().map_err(message)?;
    check(cancel)?;
    Ok(Pcm {
        path: sink.into_temp_path(),
        frames,
        peaks: waveform.finish(),
    })
}

/// A backing file opened as WAV. Compressed files are decoded into an unnamed temporary file.
struct Source {
    wav: WavReader<File>,
    kind: MediaKind,
    rate_hz: u32,
    frames: u64,
}

impl Source {
    fn open(mut file: File, cancel: &dyn Fn() -> bool) -> Result<Self, LiveAudioError> {
        check(cancel)?;
        if !file.metadata()?.is_file() {
            return Err(LiveAudioError::Message(
                "The backing track is not a regular file.".into(),
            ));
        }
        file.rewind()?;
        let mut signature = Vec::with_capacity(4);
        (&mut file).take(4).read_to_end(&mut signature)?;
        file.rewind()?;
        let kind = match &signature[..] {
            b"RIFF" | b"RF64" | b"RIFX" => MediaKind::Wav,
            b"fLaC" => MediaKind::Flac,
            _ => MediaKind::Mp3,
        };
        if kind != MediaKind::Wav {
            let mut decoded = decode_strict(file, tempfile::tempfile()?, MAX_MEDIA_SECONDS, cancel)
                .map_err(|error| match error {
                    DecodeError::Cancelled => LiveAudioError::Cancelled,
                    error => message(error),
                })?;
            decoded.rewind()?;
            file = decoded;
        }
        let wav = WavReader::from_reader(file).map_err(message)?;
        let rate_hz = wav.info().sample_rate_hz;
        let frames = wav.info().frame_count;
        if frames == 0 {
            return Err(LiveAudioError::Message(
                "The backing track is empty.".into(),
            ));
        }
        if frames > MAX_MEDIA_SECONDS * u64::from(rate_hz) {
            return Err(LiveAudioError::Message(
                "The backing track is longer than 20 minutes.".into(),
            ));
        }
        Ok(Self {
            wav,
            kind,
            rate_hz,
            frames,
        })
    }
}

/// Passes the whole track on as stereo blocks. Non-finite samples are an error of the reader.
fn read_blocks(
    reader: &mut RateReader,
    cancel: &dyn Fn() -> bool,
    mut take: impl FnMut(&[[f32; 2]]) -> Result<(), LiveAudioError>,
) -> Result<(), LiveAudioError> {
    let frames = reader.output_frame_count();
    if frames == 0 {
        return Err(LiveAudioError::Message(
            "The backing track is empty.".into(),
        ));
    }
    let mut block = vec![[0.; 2]; BLOCK_FRAMES];
    let mut first = 0;
    while first < frames {
        check(cancel)?;
        let read = reader.read_at(first, &mut block).map_err(message)?;
        take(&block[..read])?;
        first += read as u64;
    }
    Ok(())
}

struct Waveform {
    bucket_frames: u64,
    filled: u64,
    current: Peak,
    peaks: Vec<Peak>,
}

impl Waveform {
    fn new(frames: u64) -> Self {
        Self {
            bucket_frames: frames.div_ceil(PEAK_BUCKETS).max(1),
            filled: 0,
            current: Peak { min: 0., max: 0. },
            peaks: Vec::new(),
        }
    }

    fn push(&mut self, block: &[[f32; 2]]) {
        for &[left, right] in block {
            let peak = Peak {
                min: left.min(right),
                max: left.max(right),
            };
            self.current = if self.filled == 0 {
                peak
            } else {
                self.current.merge(peak)
            };
            self.filled += 1;
            if self.filled == self.bucket_frames {
                self.peaks.push(self.current);
                self.filled = 0;
            }
        }
    }

    fn finish(mut self) -> Arc<[Peak]> {
        if self.filled > 0 {
            self.peaks.push(self.current);
        }
        self.peaks.into()
    }
}

/// The measured beats as far as a grid can hold them.
fn beat_map(meter: Meter, duration: Time, estimate: &BeatEstimate) -> Option<BeatMap> {
    let beats: Vec<Time> = estimate
        .frames()
        .iter()
        .map_while(|&frame| Time::from_frames(frame, ANALYSIS_RATE_HZ).ok())
        .take_while(|&beat| beat < duration)
        .collect();
    BeatMap::new(
        meter,
        duration,
        beats,
        estimate.first_downbeat(),
        estimate.downbeat_certain(),
    )
    .ok()
}

fn song_key(estimate: KeyEstimate) -> SongKey {
    SongKey {
        root: estimate.root,
        mode: match estimate.mode {
            KeyMode::Major => live::KeyMode::Major,
            KeyMode::Minor => live::KeyMode::Minor,
        },
        estimated: true,
    }
}

fn check(cancel: &dyn Fn() -> bool) -> Result<(), LiveAudioError> {
    if cancel() {
        Err(LiveAudioError::Cancelled)
    } else {
        Ok(())
    }
}

fn mismatch() -> LiveAudioError {
    LiveAudioError::Message("The backing track does not match the live set.".into())
}

fn message(error: impl std::fmt::Display) -> LiveAudioError {
    LiveAudioError::Message(error.to_string())
}

#[cfg(test)]
mod tests;
