use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

use thiserror::Error;

mod write;

pub use write::{
    RECORDING_HEADER_BYTES, RecordingWriter, WavSpec, WavWriter, copy_recording_prefix,
    recording_frames, recording_max_frames,
};

pub const SAMPLE_RATES_HZ: [u32; 13] = [
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400,
    192_000,
];
const SCRATCH_BYTES: usize = 8192;
const PROBE_FRAMES: usize = 1024;
const RF64_SENTINEL: u32 = u32::MAX;
const WAVE_SUBTYPE_SUFFIX: [u8; 14] = [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WavError {
    #[error("Cannot read WAV: {0}")]
    Io(#[from] io::Error),
    #[error("Cannot write WAV: {0}")]
    Write(#[source] io::Error),
    #[error("Invalid WAV: {0}")]
    Invalid(&'static str),
    #[error(
        "{0}. Supported formats: little-endian RIFF/RF64 WAVE, mono/stereo PCM 8/16/24/32-bit or 32-bit IEEE float, 8–192 kHz at supported rates"
    )]
    Unsupported(&'static str),
    #[error("Unsupported WAV sample rate: {0} Hz")]
    UnsupportedSampleRate(u32),
    #[error("Unsupported output sample rate: {0} Hz")]
    UnsupportedOutputRate(u32),
    #[error("The sample buffer does not contain a whole number of source frames")]
    UnalignedBuffer,
    #[error("Non-finite IEEE float sample at source frame {frame}, channel {channel}")]
    NonFinite { frame: u64, channel: usize },
    #[error("{0} exceeds the supported WAV frame or byte range")]
    Overflow(&'static str),
    #[error("The requested output frame window does not fit the destination buffer")]
    OutputWindow,
    #[error("WAV resampling failed: {0}")]
    Resampling(String),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WavContainer {
    Riff,
    Rf64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SampleFormat {
    PcmU8,
    PcmI16,
    PcmI24,
    PcmI32,
    Float32,
}

impl SampleFormat {
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::PcmU8 => 1,
            Self::PcmI16 => 2,
            Self::PcmI24 => 3,
            Self::PcmI32 | Self::Float32 => 4,
        }
    }

    fn decode(self, bytes: &[u8]) -> f32 {
        match self {
            Self::PcmU8 => (f32::from(bytes[0]) - 128.0) / 128.0,
            Self::PcmI16 => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32_768.0,
            Self::PcmI24 => {
                (i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8) as f32 / 8_388_608.0
            }
            Self::PcmI32 => {
                i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32
                    / 2_147_483_648.0
            }
            Self::Float32 => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        }
    }

    /// What a reader gets back after `value` is written in this format.
    pub fn stored(self, value: f32) -> f32 {
        let mut bytes = [0; 4];
        let bytes = &mut bytes[..self.bytes_per_sample()];
        self.encode(value, bytes);
        self.decode(bytes)
    }

    /// Rounds PCM to the nearest step without dither; values beyond full scale are clipped.
    fn encode(self, value: f32, out: &mut [u8]) {
        let pcm = value.clamp(-1.0, 1.0);
        match self {
            Self::PcmU8 => out[0] = ((pcm * 128.0).round() + 128.0).clamp(0.0, 255.0) as u8,
            Self::PcmI16 => {
                let sample = (pcm * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
                out.copy_from_slice(&sample.to_le_bytes());
            }
            Self::PcmI24 => {
                let sample = (pcm * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
                out.copy_from_slice(&sample.to_le_bytes()[..3]);
            }
            Self::PcmI32 => {
                // f64 represents the positive limit exactly; f32 would round it up to 2^31.
                let sample = (f64::from(pcm) * 2_147_483_648.0)
                    .round()
                    .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
                out.copy_from_slice(&sample.to_le_bytes());
            }
            Self::Float32 => out.copy_from_slice(&value.to_le_bytes()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub struct WavInfo {
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub frame_count: u64,
    pub sample_format: SampleFormat,
    pub container: WavContainer,
    pub data_offset_bytes: u64,
    pub file_len_bytes: u64,
    /// The tempo of the file's `acid` chunk, in billionths of a beat per minute. `None` when
    /// the chunk is absent, short, repeated or names a tempo outside 1 to 65535 BPM.
    pub acid_nano_bpm: Option<u64>,
}

pub struct WavReader<R = File> {
    source: R,
    info: WavInfo,
    scratch: [u8; SCRATCH_BYTES],
    next_frame: Option<u64>,
}

impl WavReader<File> {
    pub fn open(path: &Path) -> Result<Self, WavError> {
        // Check before opening too: opening a FIFO for reading can block.
        if !fs::metadata(path)?.is_file() {
            return Err(WavError::Unsupported("The source is not a regular file"));
        }
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(WavError::Unsupported("The source is not a regular file"));
        }
        Self::from_reader(file)
    }
}

impl<R: Read + Seek> WavReader<R> {
    pub fn from_reader(mut source: R) -> Result<Self, WavError> {
        let info = header(&mut source)?;
        Ok(Self {
            source,
            info,
            scratch: [0; SCRATCH_BYTES],
            next_frame: None,
        })
    }

    pub const fn info(&self) -> &WavInfo {
        &self.info
    }

    /// Reads whole source frames. Returns a short count only at EOF; the unused tail is untouched.
    pub fn read_at(
        &mut self,
        first_frame: u64,
        interleaved: &mut [f32],
    ) -> Result<usize, WavError> {
        let channels = usize::from(self.info.channels);
        if !interleaved.len().is_multiple_of(channels) {
            return Err(WavError::UnalignedBuffer);
        }
        let frames = ((interleaved.len() / channels) as u64)
            .min(self.info.frame_count.saturating_sub(first_frame)) as usize;
        if frames == 0 {
            return Ok(0);
        }
        let format = self.info.sample_format;
        let sample_bytes = format.bytes_per_sample();
        let frame_bytes = channels * sample_bytes;
        if self.next_frame.take() != Some(first_frame) {
            // The header validation bounds every address within the data chunk.
            let offset_bytes = self.info.data_offset_bytes + first_frame * frame_bytes as u64;
            self.source.seek(SeekFrom::Start(offset_bytes))?;
        }
        let batch_samples = (self.scratch.len() / frame_bytes) * channels;
        for (batch_index, samples) in interleaved[..frames * channels]
            .chunks_mut(batch_samples)
            .enumerate()
        {
            let bytes = &mut self.scratch[..samples.len() * sample_bytes];
            self.source.read_exact(bytes)?;
            for (index, (out, sample)) in samples
                .iter_mut()
                .zip(bytes.chunks_exact(sample_bytes))
                .enumerate()
            {
                let value = format.decode(sample);
                if !value.is_finite() {
                    let sample_index = batch_index * batch_samples + index;
                    return Err(WavError::NonFinite {
                        frame: first_frame + (sample_index / channels) as u64,
                        channel: sample_index % channels,
                    });
                }
                *out = value;
            }
        }
        self.next_frame = Some(first_frame + frames as u64);
        Ok(frames)
    }
}

/// Validates the header and up to one block at each end without scanning the source.
pub fn probe(path: &Path) -> Result<WavInfo, WavError> {
    let mut reader = WavReader::open(path)?;
    let info = *reader.info();
    let mut scratch = [0.0; PROBE_FRAMES * 2];
    let block = &mut scratch[..PROBE_FRAMES * usize::from(info.channels)];
    reader.read_at(0, block)?;
    if info.frame_count > PROBE_FRAMES as u64 {
        reader.read_at(info.frame_count - PROBE_FRAMES as u64, block)?;
    }
    Ok(info)
}

fn header(source: &mut (impl Read + Seek)) -> Result<WavInfo, WavError> {
    let file_len_bytes = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(0))?;
    let signature = read::<4>(source)?;
    let container = match &signature {
        b"RIFF" => WavContainer::Riff,
        b"RF64" => WavContainer::Rf64,
        b"RIFX" => return Err(WavError::Unsupported("Big-endian RIFX is not supported")),
        b"fLaC" => return Err(WavError::Unsupported("The source is FLAC, not WAV")),
        b"OggS" => return Err(WavError::Unsupported("The source is Ogg, not WAV")),
        b"FORM" => return Err(WavError::Unsupported("The source is IFF/AIFF, not WAV")),
        [0xff, sync, ..] if sync & 0xe0 == 0xe0 => {
            return Err(WavError::Unsupported(
                "The source has an MPEG audio signature, not WAV",
            ));
        }
        [b'I', b'D', b'3', _] => {
            return Err(WavError::Unsupported(
                "The source has an ID3 tag, not a WAV header",
            ));
        }
        _ => {
            return Err(WavError::Unsupported(
                "The source has no RIFF/RF64 signature",
            ));
        }
    };
    let size = u32::from_le_bytes(read(source)?);
    if &read::<4>(source)? != b"WAVE" {
        return Err(WavError::Unsupported("The RIFF/RF64 source is not WAVE"));
    }
    let (riff_end_bytes, mut cursor_bytes, rf64) = match container {
        WavContainer::Riff => (u64::from(size) + 8, 12, None),
        WavContainer::Rf64 => {
            if size != RF64_SENTINEL || file_len_bytes < 20 || &read::<4>(source)? != b"ds64" {
                return Err(WavError::Invalid(
                    "RF64 requires a size marker and a leading ds64 chunk",
                ));
            }
            let size_bytes = u64::from(u32::from_le_bytes(read(source)?));
            let chunk_end_bytes = padded_end(20, size_bytes)?;
            if size_bytes < 28
                || size_bytes == u64::from(RF64_SENTINEL)
                || chunk_end_bytes > file_len_bytes
            {
                return Err(WavError::Invalid("invalid RF64 ds64 chunk size"));
            }
            let riff_end_bytes = u64::from_le_bytes(read(source)?)
                .checked_add(8)
                .ok_or(WavError::Overflow("RIFF size"))?;
            let data_bytes = u64::from_le_bytes(read(source)?);
            let sample_count = u64::from_le_bytes(read(source)?);
            let table_count = u64::from(u32::from_le_bytes(read(source)?));
            if 28 + table_count * 12 > size_bytes || chunk_end_bytes > riff_end_bytes {
                return Err(WavError::Invalid(
                    "RF64 ds64 table exceeds its chunk or RIFF bounds",
                ));
            }
            (
                riff_end_bytes,
                chunk_end_bytes,
                Some((data_bytes, sample_count)),
            )
        }
    };
    if riff_end_bytes > file_len_bytes || cursor_bytes > riff_end_bytes {
        return Err(WavError::Invalid(
            "RIFF size does not match the file bounds",
        ));
    }
    let mut fmt = None;
    let mut data = None;
    let mut acid = None;
    while cursor_bytes < riff_end_bytes {
        if riff_end_bytes - cursor_bytes < 8 {
            return Err(WavError::Invalid(
                "partial chunk header at the RIFF boundary",
            ));
        }
        source.seek(SeekFrom::Start(cursor_bytes))?;
        let id = read::<4>(source)?;
        let size = u32::from_le_bytes(read(source)?);
        let body_bytes = cursor_bytes + 8;
        let size_bytes = match (size, &id, rf64) {
            (RF64_SENTINEL, b"data", Some((data_bytes, _))) => data_bytes,
            (_, b"data", Some(_)) => return Err(WavError::Invalid("RF64 data has no size marker")),
            (RF64_SENTINEL, _, _) => {
                return Err(WavError::Unsupported(
                    "An additional chunk uses a 64-bit size marker",
                ));
            }
            (size, _, _) => u64::from(size),
        };
        cursor_bytes = padded_end(body_bytes, size_bytes)?;
        if cursor_bytes > riff_end_bytes {
            return Err(WavError::Invalid(
                "a chunk or its padding exceeds the RIFF bounds",
            ));
        }
        match &id {
            b"fmt " if fmt.is_none() => fmt = Some(read_format(source, size_bytes)?),
            b"fmt " => return Err(WavError::Invalid("multiple fmt chunks")),
            b"data" if fmt.is_none() => return Err(WavError::Invalid("data precedes fmt")),
            b"data" if data.is_none() => data = Some((body_bytes, size_bytes)),
            b"data" => return Err(WavError::Invalid("multiple data chunks")),
            // Repeated chunks may disagree, so neither is trusted.
            b"acid" if acid.is_some() => acid = Some(None),
            b"acid" => acid = Some(read_acid(source, size_bytes)?),
            b"ds64" if rf64.is_some() => {
                return Err(WavError::Invalid("multiple RF64 ds64 chunks"));
            }
            _ => {}
        }
    }
    let (sample_rate_hz, channels, sample_format) =
        fmt.ok_or(WavError::Invalid("missing fmt chunk"))?;
    let (data_offset_bytes, data_bytes) = data.ok_or(WavError::Invalid("missing data chunk"))?;
    let frame_bytes = sample_format.bytes_per_sample() as u64 * u64::from(channels);
    if data_bytes == 0 || !data_bytes.is_multiple_of(frame_bytes) {
        return Err(WavError::Invalid(
            "data is empty or contains a partial frame",
        ));
    }
    let frame_count = data_bytes / frame_bytes;
    if let Some((_, sample_count)) = rf64
        && sample_count != 0
        && sample_count != frame_count
    {
        return Err(WavError::Invalid(
            "RF64 ds64 sample count does not match data size",
        ));
    }
    Ok(WavInfo {
        sample_rate_hz,
        channels,
        frame_count,
        sample_format,
        container,
        data_offset_bytes,
        file_len_bytes,
        acid_nano_bpm: acid.flatten(),
    })
}

/// The tempo follows 20 bytes of loop flags, root note, beat count and meter.
fn read_acid(source: &mut (impl Read + Seek), size_bytes: u64) -> io::Result<Option<u64>> {
    if size_bytes < 24 {
        return Ok(None);
    }
    source.seek(SeekFrom::Current(20))?;
    let bpm = f64::from(f32::from_le_bytes(read(source)?));
    Ok((1.0..=65_535.0)
        .contains(&bpm)
        .then(|| (bpm * 1e9).round() as u64))
}

fn padded_end(body_bytes: u64, size_bytes: u64) -> Result<u64, WavError> {
    body_bytes
        .checked_add(size_bytes)
        .and_then(|end| end.checked_add(size_bytes % 2))
        .ok_or(WavError::Overflow("WAV chunk size"))
}

fn read_format(
    source: &mut impl Read,
    size_bytes: u64,
) -> Result<(u32, u16, SampleFormat), WavError> {
    if size_bytes < 16 {
        return Err(WavError::Invalid("fmt chunk is too short"));
    }
    let mut tag = u16::from_le_bytes(read(source)?);
    let channels = u16::from_le_bytes(read(source)?);
    let sample_rate_hz = u32::from_le_bytes(read(source)?);
    let byte_rate = u32::from_le_bytes(read(source)?);
    let align_bytes = u16::from_le_bytes(read(source)?);
    let bits = u16::from_le_bytes(read(source)?);
    if tag == 0xfffe {
        if size_bytes < 40 {
            return Err(WavError::Invalid("extensible fmt is too short"));
        }
        let extension_bytes = u16::from_le_bytes(read(source)?);
        if extension_bytes < 22 || 18 + u64::from(extension_bytes) > size_bytes {
            return Err(WavError::Invalid("invalid extensible fmt extension length"));
        }
        let valid_bits = u16::from_le_bytes(read(source)?);
        if valid_bits != bits {
            return Err(WavError::Unsupported(
                "Extensible WAV requires equal valid and container bit depths",
            ));
        }
        let _channel_mask = read::<4>(source)?;
        tag = u16::from_le_bytes(read(source)?);
        if read::<14>(source)? != WAVE_SUBTYPE_SUFFIX {
            return Err(WavError::Unsupported(
                "Unsupported extensible WAV subtype GUID",
            ));
        }
    }
    let sample_format = match (tag, bits) {
        (1, 8) => SampleFormat::PcmU8,
        (1, 16) => SampleFormat::PcmI16,
        (1, 24) => SampleFormat::PcmI24,
        (1, 32) => SampleFormat::PcmI32,
        (3, 32) => SampleFormat::Float32,
        (1 | 3, _) => return Err(WavError::Unsupported("Unsupported WAV bit depth")),
        _ => {
            return Err(WavError::Unsupported(
                "Compressed or unsupported WAV encoding",
            ));
        }
    };
    if !matches!(channels, 1 | 2) {
        return Err(WavError::Unsupported(
            "WAV channel count is neither mono nor stereo",
        ));
    }
    if !SAMPLE_RATES_HZ.contains(&sample_rate_hz) {
        return Err(WavError::UnsupportedSampleRate(sample_rate_hz));
    }
    if usize::from(align_bytes) != sample_format.bytes_per_sample() * usize::from(channels)
        || byte_rate != sample_rate_hz * u32::from(align_bytes)
    {
        return Err(WavError::Invalid(
            "fmt block alignment or byte rate does not match its sample layout",
        ));
    }
    Ok((sample_rate_hz, channels, sample_format))
}

fn read<const N: usize>(source: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}
