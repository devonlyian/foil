//! A finished song read from a file, to compare the mix with.

use std::{
    fs::{self, File},
    io::{self, Read},
    ops::Range,
    path::{Path, PathBuf},
};

use foil_dsp::{
    analysis::{MixMeasurement, MixMeter},
    decode::{DecodeError, decode},
    loudness::LoudnessError,
    resample::RateReader,
    wav::{WavError, WavInfo, WavReader},
};
use foil_project::time::Time;
use tempfile::TempPath;

use crate::{frame_at, ticks_at};

const MAX_SECONDS: u64 = 20 * 60;
const BLOCK_FRAMES: usize = 8192;

#[derive(Debug, thiserror::Error)]
pub enum ReferenceAudioError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Wav(#[from] WavError),
    #[error(transparent)]
    Decode(DecodeError),
    #[error(transparent)]
    Loudness(#[from] LoudnessError),
    #[error("{} changed. Choose the reference again", .0.display())]
    Changed(PathBuf),
    #[error("The reference is longer than 20 minutes")]
    TooLong,
    #[error("Cancelled")]
    Cancelled,
}

impl From<DecodeError> for ReferenceAudioError {
    fn from(error: DecodeError) -> Self {
        match error {
            DecodeError::TooLong => Self::TooLong,
            DecodeError::Cancelled => Self::Cancelled,
            error => Self::Decode(error),
        }
    }
}

/// A file with another signature is taken for a compressed one.
fn is_wav(path: &Path) -> io::Result<bool> {
    let mut signature = Vec::new();
    File::open(path)?.take(4).read_to_end(&mut signature)?;
    Ok(matches!(&signature[..], b"RIFF" | b"RF64" | b"RIFX"))
}

/// A reference file opened for measuring and listening. Every read opens the file again and
/// checks that it is still the same.
#[derive(Debug)]
pub struct ReferenceAudio {
    /// Canonical.
    path: PathBuf,
    /// The sound of a compressed file as WAV. It is deleted with this value.
    decoded: Option<TempPath>,
    /// Of the WAV that is read.
    info: WavInfo,
}

impl ReferenceAudio {
    /// Reads files; use outside the audio callback.
    pub fn open(path: &Path, cancelled: impl Fn() -> bool) -> Result<Self, ReferenceAudioError> {
        if cancelled() {
            return Err(ReferenceAudioError::Cancelled);
        }
        // A path of another system would be looked up in the folder that Foil runs in.
        if !path.is_absolute() {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        let path = path.canonicalize()?;
        // Opening a FIFO can block, so the WAV reader refuses what is not a regular file.
        let decoded = if fs::metadata(&path)?.is_file() && !is_wav(&path)? {
            let mut wav = tempfile::Builder::new()
                .prefix("foil-reference-")
                .suffix(".wav")
                .tempfile()?;
            decode(
                File::open(&path)?,
                wav.as_file_mut(),
                MAX_SECONDS,
                cancelled,
            )?;
            Some(wav.into_temp_path())
        } else {
            None
        };
        let info = *WavReader::open(decoded.as_deref().unwrap_or(&path))?.info();
        if info.frame_count > MAX_SECONDS * u64::from(info.sample_rate_hz) {
            return Err(ReferenceAudioError::TooLong);
        }
        Ok(Self {
            path,
            decoded,
            info,
        })
    }

    /// The file that was opened, also if it had to be decoded.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn duration(&self) -> Time {
        Time::from_ticks(ticks_at(self.info.frame_count, self.info.sample_rate_hz))
    }

    /// Reads the file at `rate_hz`.
    pub(crate) fn reader(&self, rate_hz: u32) -> Result<RateReader, ReferenceAudioError> {
        let reader = WavReader::open(self.decoded.as_deref().unwrap_or(&self.path))?;
        if *reader.info() != self.info {
            return Err(ReferenceAudioError::Changed(self.path.clone()));
        }
        Ok(RateReader::new(reader, rate_hz)?)
    }

    /// Measures a part of the file, up to its end, at its own sample rate.
    pub fn measure(
        &self,
        range: Range<Time>,
        cancelled: impl Fn() -> bool,
    ) -> Result<MixMeasurement, ReferenceAudioError> {
        let rate_hz = self.info.sample_rate_hz;
        let mut reader = self.reader(rate_hz)?;
        let mut meter = MixMeter::new(rate_hz)?;
        let mut block = vec![[0.; 2]; BLOCK_FRAMES];
        let end = frame_at(range.end.ticks(), rate_hz).min(self.info.frame_count);
        let mut first = frame_at(range.start.ticks(), rate_hz);
        while first < end {
            if cancelled() {
                return Err(ReferenceAudioError::Cancelled);
            }
            let len = (end - first).min(BLOCK_FRAMES as u64) as usize;
            let read = reader.read_at(first, &mut block[..len])?;
            meter.add_frames(&block[..read])?;
            first += len as u64;
        }
        Ok(meter.finish()?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{f32::consts::TAU, fs::File};

    use foil_dsp::wav::RecordingWriter;

    use super::*;
    use crate::project::tests::time;

    const RATE: u32 = 48_000;

    pub(crate) fn write(
        path: &Path,
        rate_hz: u32,
        channels: u16,
        samples: impl IntoIterator<Item = f32>,
    ) {
        let sink = File::create(path).unwrap();
        let mut writer = RecordingWriter::new(sink, rate_hz, channels).unwrap();
        for sample in samples {
            writer
                .write_interleaved(&[sample; 2][..usize::from(channels)])
                .unwrap();
        }
        writer.finish().unwrap();
    }

    /// A 1 kHz sine.
    pub(crate) fn tone(rate_hz: u32, seconds: u32, db: f32) -> impl Iterator<Item = f32> {
        let peak = 10_f32.powf(db / 20.);
        (0..seconds * rate_hz).map(move |frame| {
            let cycle = (frame * 1_000 % rate_hz) as f32 / rate_hz as f32;
            peak * (TAU * cycle).sin()
        })
    }

    fn assert_near(value: Option<f64>, expected: f64) {
        let value = value.unwrap();
        assert!((value - expected).abs() <= 0.1, "{value} != {expected}");
    }

    #[test]
    fn mono_and_stereo_references_measure_the_same() {
        let dir = tempfile::tempdir().unwrap();
        for channels in [1, 2] {
            let path = dir.path().join(format!("{channels}.wav"));
            write(&path, RATE, channels, tone(RATE, 8, -23.));
            let audio = ReferenceAudio::open(&path, || false).unwrap();
            assert_eq!(audio.path(), path.canonicalize().unwrap());
            assert_eq!(audio.duration(), time(8 * u64::from(RATE)));
            let whole = audio
                .measure(Time::ZERO..audio.duration(), || false)
                .unwrap();
            assert_near(whole.integrated_lufs, -23.);
            assert!(whole.octaves_db.unwrap()[5].abs() < 0.05);
        }
    }

    #[test]
    fn only_the_requested_part_counts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steps.wav");
        write(
            &path,
            RATE,
            2,
            tone(RATE, 4, -43.).chain(tone(RATE, 4, -23.)),
        );
        let audio = ReferenceAudio::open(&path, || false).unwrap();
        let seconds = |seconds: u64| time(seconds * u64::from(RATE));
        let measure = |range| audio.measure(range, || false).unwrap().integrated_lufs;
        assert_near(measure(Time::ZERO..seconds(4)), -43.);
        // The end of the range is past the end of the file.
        assert_near(measure(seconds(4)..seconds(60)), -23.);
        assert_eq!(measure(seconds(9)..seconds(10)), None);
    }

    #[test]
    fn a_changed_or_cancelled_reference_is_not_measured() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        write(&path, RATE, 1, tone(RATE, 2, -23.));
        assert!(matches!(
            ReferenceAudio::open(&path, || true),
            Err(ReferenceAudioError::Cancelled)
        ));
        let audio = ReferenceAudio::open(&path, || false).unwrap();
        let whole = Time::ZERO..audio.duration();
        assert!(matches!(
            audio.measure(whole.clone(), || true),
            Err(ReferenceAudioError::Cancelled)
        ));
        write(&path, RATE, 1, tone(RATE, 1, -23.));
        assert!(matches!(
            audio.measure(whole, || false),
            Err(ReferenceAudioError::Changed(_))
        ));
    }

    #[test]
    fn a_compressed_reference_is_read_from_a_copy_that_goes_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.mp3");
        fs::write(&path, include_bytes!("../../foil-dsp/src/decode/tone.mp3")).unwrap();
        let audio = ReferenceAudio::open(&path, || false).unwrap();
        assert_eq!(audio.path(), path.canonicalize().unwrap());
        assert!((audio.duration().seconds() - 1.).abs() < 0.03);
        let whole = audio
            .measure(Time::ZERO..audio.duration(), || false)
            .unwrap();
        // A quarter of full scale, which the encoder lowered by 0.4 dB.
        assert_near(whole.integrated_lufs, -12.5);
        let copy = audio.decoded.as_ref().unwrap().to_path_buf();
        assert!(copy.is_file());
        drop(audio);
        assert!(!copy.exists());

        fs::write(&path, "not audio").unwrap();
        assert!(matches!(
            ReferenceAudio::open(&path, || false),
            Err(ReferenceAudioError::Decode(DecodeError::Unsupported))
        ));
    }

    #[test]
    fn a_path_of_another_system_and_an_empty_file_are_refused() {
        // This file exists in the folder that the test runs in.
        assert!(Path::new("Cargo.toml").exists());
        assert!(matches!(
            ReferenceAudio::open(Path::new("Cargo.toml"), || false),
            Err(ReferenceAudioError::Io(error)) if error.kind() == io::ErrorKind::NotFound
        ));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.wav");
        write(&path, RATE, 1, [0.]);
        let mut wav = std::fs::read(&path).unwrap();
        // Leaves the header, with no sound behind it.
        let data = wav.windows(4).position(|id| id == b"data").unwrap();
        wav.truncate(data + 8);
        wav[data + 4..].fill(0);
        let size = wav.len() as u32 - 8;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        std::fs::write(&path, wav).unwrap();
        assert!(matches!(
            ReferenceAudio::open(&path, || false),
            Err(ReferenceAudioError::Wav(WavError::Invalid(_)))
        ));
    }

    #[test]
    fn references_longer_than_twenty_minutes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.wav");
        let open = |frames: u64| {
            let sink = File::create(&path).unwrap();
            let mut writer = RecordingWriter::new(sink, 8_000, 1).unwrap();
            writer
                .write_interleaved(&vec![0.; frames as usize])
                .unwrap();
            writer.finish().unwrap();
            ReferenceAudio::open(&path, || false)
        };
        assert!(open(MAX_SECONDS * 8_000).is_ok());
        assert!(matches!(
            open(MAX_SECONDS * 8_000 + 1),
            Err(ReferenceAudioError::TooLong)
        ));
    }
}
