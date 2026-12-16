use std::io::Write;

use super::{SAMPLE_RATES_HZ, SCRATCH_BYTES, SampleFormat, WavError};

const CHANNELS: u16 = 2;
const PCM_HEADER_BYTES: usize = 44;
const FLOAT_HEADER_BYTES: usize = 58;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WavSpec {
    pub sample_rate_hz: u32,
    pub sample_format: SampleFormat,
    pub frame_count: u64,
}

impl WavSpec {
    pub fn validate(&self) -> Result<(), WavError> {
        self.data_bytes().map(|_| ())
    }

    const fn header_bytes(&self) -> usize {
        match self.sample_format {
            SampleFormat::Float32 => FLOAT_HEADER_BYTES,
            _ => PCM_HEADER_BYTES,
        }
    }

    const fn frame_bytes(&self) -> usize {
        self.sample_format.bytes_per_sample() * CHANNELS as usize
    }

    /// The data chunk size. A plain RIFF header must fit the whole file size in 32 bits.
    fn data_bytes(&self) -> Result<u32, WavError> {
        if !SAMPLE_RATES_HZ.contains(&self.sample_rate_hz) {
            return Err(WavError::UnsupportedSampleRate(self.sample_rate_hz));
        }
        if self.frame_count == 0 {
            return Err(WavError::Invalid("a WAV file needs at least one frame"));
        }
        self.frame_count
            .checked_mul(self.frame_bytes() as u64)
            .filter(|data_bytes| {
                data_bytes + (self.header_bytes() as u64 - 8) <= u64::from(u32::MAX)
            })
            .map(|data_bytes| data_bytes as u32)
            .ok_or(WavError::Overflow("The WAV data"))
    }

    fn header(&self) -> Result<([u8; FLOAT_HEADER_BYTES], usize), WavError> {
        let data_bytes = self.data_bytes()?;
        let header_bytes = self.header_bytes();
        let format = self.sample_format;
        let align_bytes = self.frame_bytes() as u16;
        let mut header = [0; FLOAT_HEADER_BYTES];
        let mut at = 0;
        let mut put = |bytes: &[u8]| {
            header[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        };
        put(b"RIFF");
        put(&(data_bytes + header_bytes as u32 - 8).to_le_bytes());
        put(b"WAVE");
        put(b"fmt ");
        let float = format == SampleFormat::Float32;
        put(&(if float { 18u32 } else { 16 }).to_le_bytes());
        put(&(if float { 3u16 } else { 1 }).to_le_bytes());
        put(&CHANNELS.to_le_bytes());
        put(&self.sample_rate_hz.to_le_bytes());
        put(&(self.sample_rate_hz * u32::from(align_bytes)).to_le_bytes());
        put(&align_bytes.to_le_bytes());
        put(&(format.bytes_per_sample() as u16 * 8).to_le_bytes());
        if float {
            // Non-PCM formats carry a cbSize field and a fact chunk with the frame count.
            put(&0u16.to_le_bytes());
            put(b"fact");
            put(&4u32.to_le_bytes());
            put(&(self.frame_count as u32).to_le_bytes());
        }
        put(b"data");
        put(&data_bytes.to_le_bytes());
        Ok((header, header_bytes))
    }
}

/// Streams stereo frames into a RIFF WAVE file whose length is known up front, so the
/// header is written once and the sink never needs to seek.
pub struct WavWriter<W> {
    sink: W,
    format: SampleFormat,
    remaining_frames: u64,
    scratch: [u8; SCRATCH_BYTES],
}

impl<W: Write> WavWriter<W> {
    pub fn new(mut sink: W, spec: WavSpec) -> Result<Self, WavError> {
        let (header, header_bytes) = spec.header()?;
        sink.write_all(&header[..header_bytes])
            .map_err(WavError::Write)?;
        Ok(Self {
            sink,
            format: spec.sample_format,
            remaining_frames: spec.frame_count,
            scratch: [0; SCRATCH_BYTES],
        })
    }

    pub fn write_frames(&mut self, frames: &[[f32; 2]]) -> Result<(), WavError> {
        if frames.len() as u64 > self.remaining_frames {
            return Err(WavError::Invalid(
                "more frames than the WAV header declares",
            ));
        }
        let sample_bytes = self.format.bytes_per_sample();
        let frame_bytes = sample_bytes * usize::from(CHANNELS);
        for batch in frames.chunks(SCRATCH_BYTES / frame_bytes) {
            let bytes = &mut self.scratch[..batch.len() * frame_bytes];
            for (frame, out) in batch.iter().zip(bytes.chunks_exact_mut(frame_bytes)) {
                let (left, right) = out.split_at_mut(sample_bytes);
                self.format.encode(frame[0], left);
                self.format.encode(frame[1], right);
            }
            self.sink.write_all(bytes).map_err(WavError::Write)?;
        }
        self.remaining_frames -= frames.len() as u64;
        Ok(())
    }

    pub fn finish(mut self) -> Result<W, WavError> {
        if self.remaining_frames != 0 {
            return Err(WavError::Invalid(
                "fewer frames than the WAV header declares",
            ));
        }
        self.sink.flush().map_err(WavError::Write)?;
        Ok(self.sink)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::wav::WavReader;

    fn write(spec: WavSpec, frames: &[[f32; 2]]) -> Vec<u8> {
        let mut writer = WavWriter::new(Cursor::new(Vec::new()), spec).unwrap();
        writer.write_frames(frames).unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn spec(sample_format: SampleFormat, frame_count: u64) -> WavSpec {
        WavSpec {
            sample_rate_hz: 48_000,
            sample_format,
            frame_count,
        }
    }

    fn read(bytes: Vec<u8>) -> (crate::wav::WavInfo, Vec<f32>) {
        let mut reader = WavReader::from_reader(Cursor::new(bytes)).unwrap();
        let info = *reader.info();
        let mut samples = vec![0.0; info.frame_count as usize * 2];
        assert_eq!(
            reader.read_at(0, &mut samples).unwrap() as u64,
            info.frame_count
        );
        (info, samples)
    }

    #[test]
    fn every_format_round_trips_through_the_reader() {
        let cases = [
            (SampleFormat::PcmU8, 128.0, 0.0),
            (SampleFormat::PcmI16, 32_768.0, 0.0),
            (SampleFormat::PcmI24, 8_388_608.0, 0.0),
            (SampleFormat::PcmI32, 2_147_483_648.0, 1e-6),
            (SampleFormat::Float32, 1_000.0, 0.0),
        ];
        for (format, scale, tolerance) in cases {
            // Every value lies on the format's grid, so lossless formats must round-trip exactly.
            let frames: Vec<[f32; 2]> = (-128..128)
                .map(|step| {
                    let value = step as f32 / 128.0;
                    let fine = (step as f32 * 3.0).round() / scale;
                    [value, fine.clamp(-1.0, 1.0 - 1.0 / scale)]
                })
                .collect();
            let bytes = write(spec(format, frames.len() as u64), &frames);
            let (info, samples) = read(bytes);
            assert_eq!(info.sample_rate_hz, 48_000, "{format:?}");
            assert_eq!(info.channels, 2, "{format:?}");
            assert_eq!(info.sample_format, format);
            assert_eq!(info.frame_count, frames.len() as u64, "{format:?}");
            for (index, (read, written)) in samples.iter().zip(frames.iter().flatten()).enumerate()
            {
                assert!(
                    (read - written).abs() <= tolerance,
                    "{format:?} sample {index}: wrote {written}, read {read}"
                );
            }
        }
    }

    #[test]
    fn pcm_rounds_to_nearest_and_clamps_at_full_scale() {
        let frames = [[1.5, -1.5], [0.5 / 32_768.0, -0.4 / 32_768.0]];
        let bytes = write(spec(SampleFormat::PcmI16, 2), &frames);
        let samples: Vec<i16> = bytes[PCM_HEADER_BYTES..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|sample| i16::from_le_bytes(*sample))
            .collect();
        assert_eq!(samples, [32_767, -32_768, 1, 0]);

        let (_, samples) = read(write(spec(SampleFormat::Float32, 1), &[[1.5, -1.5]]));
        assert_eq!(samples, [1.5, -1.5]);
    }

    #[test]
    fn frame_count_must_match_the_header() {
        let mut writer =
            WavWriter::new(Cursor::new(Vec::new()), spec(SampleFormat::PcmI16, 1)).unwrap();
        assert!(matches!(
            writer.write_frames(&[[0.0; 2]; 2]),
            Err(WavError::Invalid(_))
        ));
        let writer =
            WavWriter::new(Cursor::new(Vec::new()), spec(SampleFormat::PcmI24, 2)).unwrap();
        assert!(matches!(writer.finish(), Err(WavError::Invalid(_))));
    }

    #[test]
    fn oversized_or_empty_specs_are_rejected_before_writing() {
        let largest_i16 = (u64::from(u32::MAX) - (PCM_HEADER_BYTES as u64 - 8)) / 4;
        let largest_float = (u64::from(u32::MAX) - (FLOAT_HEADER_BYTES as u64 - 8)) / 8;
        assert!(spec(SampleFormat::PcmI16, largest_i16).validate().is_ok());
        assert!(
            spec(SampleFormat::Float32, largest_float)
                .validate()
                .is_ok()
        );
        let rejected = [
            (spec(SampleFormat::PcmI16, 0), "empty"),
            (spec(SampleFormat::PcmI16, largest_i16 + 1), "overflow"),
            (spec(SampleFormat::Float32, largest_float + 1), "overflow"),
            (spec(SampleFormat::PcmI24, u64::MAX), "overflow"),
            (
                WavSpec {
                    sample_rate_hz: 44_000,
                    ..spec(SampleFormat::PcmI16, 1)
                },
                "rate",
            ),
        ];
        for (spec, case) in rejected {
            let mut sink = Vec::new();
            let error = WavWriter::new(&mut sink, spec).err().expect(case);
            match case {
                "empty" => assert!(matches!(error, WavError::Invalid(_)), "{error}"),
                "overflow" => assert!(matches!(error, WavError::Overflow(_)), "{error}"),
                _ => assert!(
                    matches!(error, WavError::UnsupportedSampleRate(44_000)),
                    "{error}"
                ),
            }
            assert!(sink.is_empty(), "{case}");
        }
    }
}
