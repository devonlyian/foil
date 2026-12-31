//! Turns FLAC and MP3 files into WAV, which the rest of Foil can read at any position.

use std::{
    fs::File,
    io::{self, Seek, Write},
};

use symphonia::core::{
    codecs::audio::AudioDecoderOptions,
    errors::Error,
    formats::{FormatOptions, TrackType, probe::Hint},
    io::{MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
};
use thiserror::Error;

use crate::wav::{RecordingWriter, WavError};

/// More damaged packets than this are not a scratch but a damaged file.
const MAX_DAMAGED_PACKETS: usize = 10;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DecodeError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Wav(#[from] WavError),
    #[error("Unsupported audio file. Choose a WAV, FLAC or MP3 file")]
    Unsupported,
    #[error("The audio file is damaged: {0}")]
    Damaged(String),
    #[error("The audio file has {0} channels. Choose a mono or stereo file")]
    Channels(usize),
    #[error("The audio file is too long")]
    TooLong,
    #[error("Cancelled")]
    Cancelled,
}

fn damaged(error: Error) -> DecodeError {
    match error {
        Error::IoError(error) if error.kind() != io::ErrorKind::UnexpectedEof => {
            DecodeError::Io(error)
        }
        error => DecodeError::Damaged(error.to_string()),
    }
}

/// Writes a FLAC or MP3 file as a 32-bit float WAV, without the silence an MP3 encoder added.
pub fn decode<W: Write + Seek>(
    source: File,
    sink: W,
    max_seconds: u64,
    cancelled: impl Fn() -> bool,
) -> Result<W, DecodeError> {
    decode_tolerating(source, sink, max_seconds, cancelled, MAX_DAMAGED_PACKETS)
}

/// Like [`decode`], but refuses a file with even one damaged packet.
pub fn decode_strict<W: Write + Seek>(
    source: File,
    sink: W,
    max_seconds: u64,
    cancelled: impl Fn() -> bool,
) -> Result<W, DecodeError> {
    decode_tolerating(source, sink, max_seconds, cancelled, 0)
}

fn decode_tolerating<W: Write + Seek>(
    source: File,
    sink: W,
    max_seconds: u64,
    cancelled: impl Fn() -> bool,
    max_damaged_packets: usize,
) -> Result<W, DecodeError> {
    let stream = MediaSourceStream::new(Box::new(source), MediaSourceStreamOptions::default());
    let mut format = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| match damaged(error) {
            DecodeError::Damaged(_) => DecodeError::Unsupported,
            error => error,
        })?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or(DecodeError::Unsupported)?;
    let track_id = track.id;
    let mut decoder = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .and_then(|params| {
            symphonia::default::get_codecs()
                .make_audio_decoder(params, &AudioDecoderOptions::default())
                .ok()
        })
        .ok_or(DecodeError::Unsupported)?;

    let mut sink = Some(sink);
    let mut output = None;
    let mut frames = 0;
    let mut damaged_packets = 0;
    let mut samples: Vec<f32> = Vec::new();
    while let Some(packet) = format.next_packet().map_err(damaged)? {
        if cancelled() {
            return Err(DecodeError::Cancelled);
        }
        if packet.track_id != track_id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(audio) => audio,
            Err(Error::DecodeError(_)) if damaged_packets < max_damaged_packets => {
                damaged_packets += 1;
                continue;
            }
            Err(error) => return Err(damaged(error)),
        };
        if audio.is_empty() {
            continue;
        }
        let spec = (audio.spec().rate(), audio.spec().channels().count());
        if let Some(sink) = sink.take() {
            let channels = match spec.1 {
                channels @ (1 | 2) => channels as u16,
                channels => return Err(DecodeError::Channels(channels)),
            };
            output = Some((spec, RecordingWriter::new(sink, spec.0, channels)?));
        }
        let Some((first, writer)) = &mut output else {
            unreachable!("the first packet with sound creates the writer");
        };
        if *first != spec {
            return Err(DecodeError::Damaged("the sample format changes".into()));
        }
        frames += audio.frames() as u64;
        if frames > max_seconds * u64::from(spec.0) {
            return Err(DecodeError::TooLong);
        }
        audio.copy_to_vec_interleaved(&mut samples);
        writer.write_interleaved(&samples)?;
    }
    let (_, writer) = output.ok_or_else(|| DecodeError::Damaged("it has no sound".into()))?;
    Ok(writer.finish()?)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::{
        analysis::{MixMeasurement, MixMeter},
        resample::RateReader,
        wav::WavReader,
    };

    /// One second of 1 kHz at a quarter of full scale, 44.1 kHz, stereo.
    const MP3: &[u8] = include_bytes!("decode/tone.mp3");
    const FLAC: &[u8] = include_bytes!("decode/tone.flac");
    const RATE: u32 = 44_100;

    fn decode_bytes(bytes: &[u8], max_seconds: u64) -> Result<Vec<[f32; 2]>, DecodeError> {
        let mut source = tempfile::tempfile()?;
        source.write_all(bytes)?;
        source.rewind()?;
        let wav = decode(source, Cursor::new(Vec::new()), max_seconds, || false)?;
        let mut reader = RateReader::new(WavReader::from_reader(wav)?, RATE)?;
        let mut frames = vec![[0.; 2]; reader.output_frame_count() as usize];
        reader.read_at(0, &mut frames)?;
        Ok(frames)
    }

    fn tone() -> impl Iterator<Item = f32> {
        (0..RATE).map(|frame| {
            let cycle = (frame * 1_000 % RATE) as f32 / RATE as f32;
            0.25 * (std::f32::consts::TAU * cycle).sin()
        })
    }

    fn measure(frames: &[[f32; 2]]) -> MixMeasurement {
        let mut meter = MixMeter::new(RATE).unwrap();
        meter.add_frames(frames).unwrap();
        meter.finish().unwrap()
    }

    #[test]
    fn flac_keeps_every_sample() {
        let frames = decode_bytes(FLAC, 1).unwrap();
        assert_eq!(frames.len(), RATE as usize);
        for (frame, expected) in frames.iter().zip(tone()) {
            for sample in frame {
                assert!(
                    (sample - expected).abs() <= 1. / 32_768.,
                    "{sample} {expected}"
                );
            }
        }
    }

    #[test]
    fn mp3_keeps_the_length_the_level_and_the_pitch() {
        let frames = decode_bytes(MP3, 2).unwrap();
        assert!(
            frames.len().abs_diff(RATE as usize) <= 1_152,
            "{}",
            frames.len()
        );
        let decoded = measure(&frames);
        let original = measure(&tone().map(|sample| [sample; 2]).collect::<Vec<_>>());
        let difference = decoded.rms_db.unwrap() - original.rms_db.unwrap();
        assert!(difference.abs() <= 0.5, "{difference}");
        let octaves = decoded.octaves_db.unwrap();
        assert!(octaves.iter().all(|&octave| octave <= octaves[5]));
    }

    #[test]
    fn files_that_are_not_sound_are_refused() {
        for bytes in [&b""[..], b"not audio", &[b'a'; 100_000]] {
            assert!(matches!(
                decode_bytes(bytes, 1),
                Err(DecodeError::Unsupported)
            ));
        }
        for bytes in [MP3, FLAC] {
            assert!(matches!(decode_bytes(bytes, 0), Err(DecodeError::TooLong)));
            // Half of a file may still be heard, but has to end.
            let part = decode_bytes(&bytes[..2_048], 1);
            assert!(part.is_err() || part.is_ok_and(|frames| frames.len() < RATE as usize));
        }
    }

    #[test]
    fn decoding_can_be_cancelled() {
        let mut source = tempfile::tempfile().unwrap();
        source.write_all(FLAC).unwrap();
        source.rewind().unwrap();
        assert!(matches!(
            decode(source, Cursor::new(Vec::new()), 1, || true),
            Err(DecodeError::Cancelled)
        ));
    }

    #[test]
    fn strict_decoding_refuses_a_damaged_packet_that_decode_skips() {
        let mut bytes = MP3.to_vec();
        bytes[8_567..8_867].fill(0xff);
        assert!(decode_bytes(&bytes, 2).is_ok());
        for (bytes, damaged) in [(&bytes[..], true), (MP3, false), (FLAC, false)] {
            let mut source = tempfile::tempfile().unwrap();
            source.write_all(bytes).unwrap();
            source.rewind().unwrap();
            let strict = decode_strict(source, Cursor::new(Vec::new()), 2, || false);
            assert_eq!(matches!(strict, Err(DecodeError::Damaged(_))), damaged);
            assert_eq!(strict.is_err(), damaged);
        }
    }
}
