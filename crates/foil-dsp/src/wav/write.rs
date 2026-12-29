use std::io::{self, Read, Seek, SeekFrom, Write};

use super::{SAMPLE_RATES_HZ, SCRATCH_BYTES, SampleFormat, WavError};

const STEREO: u16 = 2;
const MONO: u16 = 1;
const PCM_HEADER_BYTES: usize = 44;
pub const RECORDING_HEADER_BYTES: usize = 58;
const FLOAT_HEADER_BYTES: usize = RECORDING_HEADER_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WavSpec {
    pub sample_rate_hz: u32,
    pub sample_format: SampleFormat,
    pub frame_count: u64,
}

impl WavSpec {
    /// Checks a stereo file.
    pub fn validate(&self) -> Result<(), WavError> {
        self.data_bytes(STEREO).map(|_| ())
    }

    pub fn validate_mono(&self) -> Result<(), WavError> {
        self.data_bytes(MONO).map(|_| ())
    }

    const fn header_bytes(&self) -> usize {
        match self.sample_format {
            SampleFormat::Float32 => FLOAT_HEADER_BYTES,
            _ => PCM_HEADER_BYTES,
        }
    }

    const fn frame_bytes(&self, channels: u16) -> usize {
        self.sample_format.bytes_per_sample() * channels as usize
    }

    /// The data chunk size. A plain RIFF header must fit the whole file size in 32 bits.
    fn data_bytes(&self, channels: u16) -> Result<u32, WavError> {
        if !SAMPLE_RATES_HZ.contains(&self.sample_rate_hz) {
            return Err(WavError::UnsupportedSampleRate(self.sample_rate_hz));
        }
        if self.frame_count == 0 {
            return Err(WavError::Invalid("a WAV file needs at least one frame"));
        }
        self.frame_count
            .checked_mul(self.frame_bytes(channels) as u64)
            .filter(|&bytes| bytes <= riff_data_limit(self.header_bytes()))
            .map(|data_bytes| data_bytes as u32)
            .ok_or(WavError::Overflow("The WAV data"))
    }

    fn header(&self, channels: u16) -> Result<([u8; FLOAT_HEADER_BYTES], usize), WavError> {
        let header_bytes = self.header_bytes();
        let data_bytes = self.data_bytes(channels)?;
        Ok((
            header(
                self.sample_rate_hz,
                channels,
                self.sample_format,
                self.frame_count as u32,
                data_bytes,
            ),
            header_bytes,
        ))
    }
}

const fn riff_data_limit(header_bytes: usize) -> u64 {
    u32::MAX as u64 - (header_bytes as u64 - 8)
}

fn header(
    rate_hz: u32,
    channels: u16,
    format: SampleFormat,
    frames: u32,
    data_bytes: u32,
) -> [u8; FLOAT_HEADER_BYTES] {
    let float = format == SampleFormat::Float32;
    let header_bytes = if float {
        FLOAT_HEADER_BYTES
    } else {
        PCM_HEADER_BYTES
    };
    let align_bytes = format.bytes_per_sample() as u16 * channels;
    let mut header = [0; FLOAT_HEADER_BYTES];
    let mut at = 0;
    let mut put = |bytes: &[u8]| {
        header[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    };
    put(b"RIFF");
    put(&(data_bytes + (header_bytes as u32 - 8)).to_le_bytes());
    put(b"WAVE");
    put(b"fmt ");
    put(&(if float { 18u32 } else { 16 }).to_le_bytes());
    put(&(if float { 3u16 } else { 1 }).to_le_bytes());
    put(&channels.to_le_bytes());
    put(&rate_hz.to_le_bytes());
    put(&(rate_hz * u32::from(align_bytes)).to_le_bytes());
    put(&align_bytes.to_le_bytes());
    put(&(format.bytes_per_sample() as u16 * 8).to_le_bytes());
    if float {
        // Non-PCM formats carry a cbSize field and a fact chunk with the frame count.
        put(&0u16.to_le_bytes());
        put(b"fact");
        put(&4u32.to_le_bytes());
        put(&frames.to_le_bytes());
    }
    put(b"data");
    put(&data_bytes.to_le_bytes());
    header
}

/// Streams frames into a RIFF WAVE file whose length is known up front, so only a file that
/// `finish_at` shortens needs to seek.
pub struct WavWriter<W> {
    sink: W,
    spec: WavSpec,
    channels: u16,
    remaining_frames: u64,
    // Boxed because export passes the writer by value on worker threads with small stacks.
    scratch: Box<[u8; SCRATCH_BYTES]>,
}

impl<W: Write> WavWriter<W> {
    /// A stereo file.
    pub fn new(sink: W, spec: WavSpec) -> Result<Self, WavError> {
        Self::with_channels(sink, spec, STEREO)
    }

    /// A file with one channel, which holds the left sample of each frame.
    pub fn new_mono(sink: W, spec: WavSpec) -> Result<Self, WavError> {
        Self::with_channels(sink, spec, MONO)
    }

    fn with_channels(mut sink: W, spec: WavSpec, channels: u16) -> Result<Self, WavError> {
        let (header, header_bytes) = spec.header(channels)?;
        sink.write_all(&header[..header_bytes])
            .map_err(WavError::Write)?;
        Ok(Self {
            sink,
            spec,
            channels,
            remaining_frames: spec.frame_count,
            scratch: Box::new([0; SCRATCH_BYTES]),
        })
    }

    pub fn write_frames(&mut self, frames: &[[f32; 2]]) -> Result<(), WavError> {
        if frames.len() as u64 > self.remaining_frames {
            return Err(WavError::Invalid(
                "more frames than the WAV header declares",
            ));
        }
        let format = self.spec.sample_format;
        let sample_bytes = format.bytes_per_sample();
        let frame_bytes = self.spec.frame_bytes(self.channels);
        for batch in frames.chunks(SCRATCH_BYTES / frame_bytes) {
            let bytes = &mut self.scratch[..batch.len() * frame_bytes];
            for (frame, out) in batch.iter().zip(bytes.chunks_exact_mut(frame_bytes)) {
                // A mono frame has room for the left sample only.
                for (&sample, out) in frame.iter().zip(out.chunks_exact_mut(sample_bytes)) {
                    format.encode(sample, out);
                }
            }
            self.sink.write_all(bytes).map_err(WavError::Write)?;
        }
        self.remaining_frames -= frames.len() as u64;
        Ok(())
    }

    pub fn finish(mut self) -> Result<W, WavError> {
        self.check_written()?;
        self.sink.flush().map_err(WavError::Write)?;
        Ok(self.sink)
    }

    fn check_written(&self) -> Result<(), WavError> {
        if self.remaining_frames != 0 {
            return Err(WavError::Invalid(
                "fewer frames than the WAV header declares",
            ));
        }
        Ok(())
    }
}

impl<W: Write + Seek> WavWriter<W> {
    /// Completes a file that started at the beginning of the sink and keeps only its first
    /// `frames`. Returns the sink and the byte length to truncate it to.
    pub fn finish_at(mut self, frames: u64) -> Result<(W, u64), WavError> {
        self.check_written()?;
        if frames > self.spec.frame_count {
            return Err(WavError::Invalid("more frames than the WAV file holds"));
        }
        let spec = WavSpec {
            frame_count: frames,
            ..self.spec
        };
        let (header, header_bytes) = spec.header(self.channels)?;
        if frames < self.spec.frame_count {
            self.sink
                .seek(SeekFrom::Start(0))
                .map_err(WavError::Write)?;
            self.sink
                .write_all(&header[..header_bytes])
                .map_err(WavError::Write)?;
        }
        self.sink.flush().map_err(WavError::Write)?;
        let bytes = header_bytes as u64 + frames * spec.frame_bytes(self.channels) as u64;
        Ok((self.sink, bytes))
    }
}

const FLOAT_LENGTH_OFFSETS: [usize; 3] = [4, 46, 54];
const FLOAT_FORMAT: SampleFormat = SampleFormat::Float32;

fn recording_frame_bytes(channels: u16) -> Result<u64, WavError> {
    match channels {
        1 | 2 => Ok(u64::from(channels) * FLOAT_FORMAT.bytes_per_sample() as u64),
        _ => Err(WavError::Invalid("recordings must be mono or stereo")),
    }
}

/// Maximum whole frames in a mono or stereo 32-bit float RIFF recording.
pub fn recording_max_frames(channels: u16) -> Result<u64, WavError> {
    Ok(riff_data_limit(FLOAT_HEADER_BYTES) / recording_frame_bytes(channels)?)
}

fn recording_header(
    rate_hz: u32,
    channels: u16,
    frames: u64,
) -> Result<[u8; FLOAT_HEADER_BYTES], WavError> {
    if !SAMPLE_RATES_HZ.contains(&rate_hz) {
        return Err(WavError::UnsupportedSampleRate(rate_hz));
    }
    let frame_bytes = recording_frame_bytes(channels)?;
    if frames > riff_data_limit(FLOAT_HEADER_BYTES) / frame_bytes {
        return Err(WavError::Overflow("The WAV data"));
    }
    Ok(header(
        rate_hz,
        channels,
        FLOAT_FORMAT,
        frames as u32,
        (frames * frame_bytes) as u32,
    ))
}

/// An open-ended 32-bit float WAV. The sink starts at its current position; only
/// `finish` writes the RIFF, fact, and data lengths.
pub struct RecordingWriter<W: Write + Seek> {
    sink: W,
    header_start_bytes: u64,
    rate_hz: u32,
    channels: u16,
    written_frames: u64,
    failed_write: bool,
    scratch: [u8; SCRATCH_BYTES],
}

impl<W: Write + Seek> RecordingWriter<W> {
    pub fn new(mut sink: W, rate_hz: u32, channels: u16) -> Result<Self, WavError> {
        let header = recording_header(rate_hz, channels, 0)?;
        let header_start_bytes = sink.stream_position().map_err(WavError::Write)?;
        sink.write_all(&header).map_err(WavError::Write)?;
        Ok(Self {
            sink,
            header_start_bytes,
            rate_hz,
            channels,
            written_frames: 0,
            failed_write: false,
            scratch: [0; SCRATCH_BYTES],
        })
    }

    pub fn write_interleaved(&mut self, samples: &[f32]) -> Result<(), WavError> {
        self.check_writable()?;
        let channels = usize::from(self.channels);
        if !samples.len().is_multiple_of(channels) {
            return Err(WavError::UnalignedBuffer);
        }
        let frames = (samples.len() / channels) as u64;
        let max_frames = recording_max_frames(self.channels)?;
        let end_frame = self
            .written_frames
            .checked_add(frames)
            .filter(|&end| end <= max_frames)
            .ok_or(WavError::Overflow("The WAV data"))?;
        if let Some(index) = samples.iter().position(|sample| !sample.is_finite()) {
            return Err(WavError::NonFinite {
                frame: self.written_frames + (index / channels) as u64,
                channel: index % channels,
            });
        }
        let sample_bytes = FLOAT_FORMAT.bytes_per_sample();
        for batch in samples.chunks(SCRATCH_BYTES / sample_bytes) {
            let bytes = &mut self.scratch[..batch.len() * sample_bytes];
            for (&sample, out) in batch.iter().zip(bytes.chunks_exact_mut(sample_bytes)) {
                FLOAT_FORMAT.encode(sample, out);
            }
            if let Err(error) = self.sink.write_all(bytes) {
                self.failed_write = true;
                return Err(WavError::Write(error));
            }
        }
        self.written_frames = end_frame;
        Ok(())
    }

    pub fn get_ref(&self) -> &W {
        &self.sink
    }

    pub fn flush(&mut self) -> Result<(), WavError> {
        self.check_writable()?;
        if let Err(error) = self.sink.flush() {
            self.failed_write = true;
            return Err(WavError::Write(error));
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<W, WavError> {
        self.check_writable()?;
        if self.written_frames == 0 {
            return Err(WavError::Invalid("a WAV file needs at least one frame"));
        }
        let header = recording_header(self.rate_hz, self.channels, self.written_frames)?;
        let end_bytes = self
            .header_start_bytes
            .checked_add(
                FLOAT_HEADER_BYTES as u64
                    + self.written_frames * recording_frame_bytes(self.channels)?,
            )
            .ok_or(WavError::Overflow("The WAV position"))?;
        for offset in FLOAT_LENGTH_OFFSETS {
            self.sink
                .seek(SeekFrom::Start(self.header_start_bytes + offset as u64))
                .map_err(WavError::Write)?;
            self.sink
                .write_all(&header[offset..offset + 4])
                .map_err(WavError::Write)?;
        }
        self.sink
            .seek(SeekFrom::Start(end_bytes))
            .map_err(WavError::Write)?;
        self.flush()?;
        Ok(self.sink)
    }

    fn check_writable(&self) -> Result<(), WavError> {
        if self.failed_write {
            return Err(WavError::Invalid("a recording write already failed"));
        }
        Ok(())
    }
}

/// Validates a Foil recording header and counts whole frames actually present. An
/// unfinished file may have stale length fields and an incomplete final frame.
pub fn recording_frames(
    source: &mut (impl Read + Seek),
    rate_hz: u32,
    channels: u16,
    finalized: bool,
) -> Result<u64, WavError> {
    let frame_bytes = recording_frame_bytes(channels)?;
    let data_bytes = source
        .seek(SeekFrom::End(0))?
        .checked_sub(FLOAT_HEADER_BYTES as u64)
        .ok_or(WavError::Invalid("the recording header is incomplete"))?;
    let frames = data_bytes / frame_bytes;
    if frames > recording_max_frames(channels)? || (finalized && data_bytes % frame_bytes != 0) {
        return Err(WavError::Invalid("the recording file length is invalid"));
    }
    let mut actual = [0; FLOAT_HEADER_BYTES];
    source.rewind()?;
    source.read_exact(&mut actual)?;
    let expected = recording_header(rate_hz, channels, if finalized { frames } else { 0 })?;
    if !finalized {
        for offset in FLOAT_LENGTH_OFFSETS {
            actual[offset..offset + 4].copy_from_slice(&expected[offset..offset + 4]);
        }
    }
    if actual != expected || (finalized && frames == 0) {
        return Err(WavError::Invalid(
            "the recording header does not match its format or length",
        ));
    }
    Ok(frames)
}

/// Copies a whole-frame prefix of a Foil recording into a new WAV, recomputing
/// just the length fields. The source is never changed.
pub fn copy_recording_prefix(
    source: &mut (impl Read + Seek),
    sink: &mut impl Write,
    rate_hz: u32,
    channels: u16,
    frames: u64,
) -> Result<(), WavError> {
    if frames == 0 || frames > recording_frames(source, rate_hz, channels, false)? {
        return Err(WavError::Invalid(
            "the recovered frame range is empty or out of bounds",
        ));
    }
    let header = recording_header(rate_hz, channels, frames)?;
    sink.write_all(&header).map_err(WavError::Write)?;
    let bytes = frames * recording_frame_bytes(channels)?;
    // `recording_frames` leaves the source at the first sample.
    let copied = io::copy(&mut source.take(bytes), sink).map_err(WavError::Write)?;
    if copied != bytes {
        return Err(WavError::Invalid(
            "the recording source changed while being copied",
        ));
    }
    sink.flush().map_err(WavError::Write)
}

#[cfg(test)]
mod recording_tests;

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
    fn finishing_early_rewrites_the_lengths() {
        let frames: [[f32; 2]; 10] = std::array::from_fn(|at| {
            let value = at as f32 / 16.;
            [value, -value]
        });
        for format in [SampleFormat::PcmI16, SampleFormat::Float32] {
            let written = || {
                let mut writer = WavWriter::new(Cursor::new(Vec::new()), spec(format, 10)).unwrap();
                writer.write_frames(&frames).unwrap();
                writer
            };
            let (sink, bytes) = written().finish_at(4).unwrap();
            let mut file = sink.into_inner();
            file.truncate(bytes as usize);
            let (info, samples) = read(file);
            assert_eq!(info.frame_count, 4);
            assert_eq!(samples, frames[..4].as_flattened());
            assert!(written().finish_at(11).is_err());
        }
    }

    #[test]
    fn mono_files_keep_the_left_channel_in_every_length_field() {
        let frames: [[f32; 2]; 10] = std::array::from_fn(|at| [at as f32 / 16., -1.]);
        for format in [SampleFormat::PcmI16, SampleFormat::Float32] {
            let mut writer =
                WavWriter::new_mono(Cursor::new(Vec::new()), spec(format, 10)).unwrap();
            writer.write_frames(&frames).unwrap();
            let (sink, bytes) = writer.finish_at(7).unwrap();
            let mut file = sink.into_inner();
            let header_bytes = spec(format, 7).header_bytes();
            let sample_bytes = format.bytes_per_sample();
            assert_eq!(bytes as usize, header_bytes + 7 * sample_bytes);
            file.truncate(bytes as usize);
            let field = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
            assert_eq!(field(4) as usize, file.len() - 8);
            assert_eq!(field(28) as usize, 48_000 * sample_bytes);
            assert_eq!(field(header_bytes - 4) as usize, 7 * sample_bytes);
            assert_eq!(usize::from(file[32]), sample_bytes);

            let mut reader = WavReader::from_reader(Cursor::new(file)).unwrap();
            assert_eq!((reader.info().channels, reader.info().frame_count), (1, 7));
            let mut samples = [0.; 7];
            assert_eq!(reader.read_at(0, &mut samples).unwrap(), 7);
            assert!(
                samples
                    .into_iter()
                    .eq(frames[..7].iter().map(|frame| frame[0]))
            );
        }
    }

    #[test]
    fn a_mono_file_can_hold_twice_the_frames_of_a_stereo_one() {
        let largest = (u64::from(u32::MAX) - (FLOAT_HEADER_BYTES as u64 - 8)) / 4;
        assert!(spec(SampleFormat::Float32, largest).validate().is_err());
        assert!(spec(SampleFormat::Float32, largest).validate_mono().is_ok());
        assert!(matches!(
            spec(SampleFormat::Float32, largest + 1).validate_mono(),
            Err(WavError::Overflow(_))
        ));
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
