use std::{
    cell::Cell,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    rc::Rc,
};

use tempfile::NamedTempFile;

use crate::wav::{SampleFormat, WavContainer, WavError, WavReader, probe};

pub(crate) fn float_wave(
    rate_hz: u32,
    channels: u16,
    samples: impl IntoIterator<Item = f32>,
) -> Cursor<Vec<u8>> {
    let data: Vec<_> = samples.into_iter().flat_map(f32::to_le_bytes).collect();
    Cursor::new(wave(&format(3, channels, rate_hz, 32), &data))
}

fn format(tag: u16, channels: u16, rate_hz: u32, bits: u16) -> Vec<u8> {
    let align = channels * bits / 8;
    let mut fmt = Vec::new();
    fmt.extend(tag.to_le_bytes());
    fmt.extend(channels.to_le_bytes());
    fmt.extend(rate_hz.to_le_bytes());
    fmt.extend((rate_hz * u32::from(align)).to_le_bytes());
    fmt.extend(align.to_le_bytes());
    fmt.extend(bits.to_le_bytes());
    fmt
}

fn append_chunk(wav: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    wav.extend(id);
    wav.extend((body.len() as u32).to_le_bytes());
    wav.extend(body);
    if !body.len().is_multiple_of(2) {
        wav.push(0);
    }
}

fn riff(build: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
    build(&mut wav);
    let size = wav.len() as u32 - 8;
    wav[4..8].copy_from_slice(&size.to_le_bytes());
    wav
}

fn wave(fmt: &[u8], data: &[u8]) -> Vec<u8> {
    riff(|wav| {
        append_chunk(wav, b"fmt ", fmt);
        append_chunk(wav, b"data", data);
    })
}

fn reject(wav: Vec<u8>) {
    assert!(WavReader::from_reader(Cursor::new(wav)).is_err());
}

#[test]
fn decodes_mono_and_stereo_at_every_supported_depth() {
    let cases: [(u16, u16, SampleFormat, &[u8]); 5] = [
        (1, 8, SampleFormat::PcmU8, &[0, 192, 128]),
        (1, 16, SampleFormat::PcmI16, &[0, 128, 0, 64, 0, 0]),
        (1, 24, SampleFormat::PcmI24, &[0, 0, 128, 0, 0, 64, 0, 0, 0]),
        (
            1,
            32,
            SampleFormat::PcmI32,
            &[0, 0, 0, 128, 0, 0, 0, 64, 0, 0, 0, 0],
        ),
        (
            3,
            32,
            SampleFormat::Float32,
            &[0, 0, 128, 191, 0, 0, 0, 63, 0, 0, 0, 0],
        ),
    ];
    for (tag, bits, sample_format, data) in cases {
        for channels in [1, 2] {
            let bytes = data.repeat(usize::from(channels));
            let wav = riff(|wav| {
                append_chunk(wav, b"JUNK", &[1, 2, 3]);
                append_chunk(wav, b"fmt ", &format(tag, channels, 44_100, bits));
                append_chunk(wav, b"data", &bytes);
                append_chunk(wav, b"LIST", &[1]);
            });
            let mut reader = WavReader::from_reader(Cursor::new(wav)).unwrap();
            let info = reader.info();
            assert_eq!(info.sample_format, sample_format);
            assert_eq!(info.frame_count, 3);
            assert_eq!(info.data_offset_bytes, 56);
            let mut samples = vec![9.0; 4 * usize::from(channels)];
            assert_eq!(reader.read_at(0, &mut samples).unwrap(), 3);
            assert_eq!(
                &samples[..bytes.len() / (usize::from(bits) / 8)],
                &[-1.0, 0.5, 0.0].repeat(usize::from(channels))
            );
            assert!(
                samples[3 * usize::from(channels)..]
                    .iter()
                    .all(|&sample| sample == 9.0)
            );
            if channels == 2 {
                assert!(matches!(
                    reader.read_at(0, &mut [0.0]),
                    Err(WavError::UnalignedBuffer)
                ));
                assert_eq!(reader.read_at(1, &mut samples[..2]).unwrap(), 1);
                assert_eq!(&samples[..2], &[0.0, -1.0]);
            }
        }
    }
}

#[test]
fn narrow_extensible_pcm_decodes_samples_at_each_depth() {
    for (bits, data, sample_format) in [
        (8, &[64, 192][..], SampleFormat::PcmU8),
        (16, &[0, 192, 0, 64], SampleFormat::PcmI16),
        (24, &[0, 0, 192, 0, 0, 64], SampleFormat::PcmI24),
    ] {
        let mut fmt = format(0xfffe, 2, 48_000, bits);
        fmt.extend([22, 0, bits as u8, 0, 3, 0, 0, 0]);
        fmt.extend([1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]);
        let mut reader = WavReader::from_reader(Cursor::new(wave(&fmt, data))).unwrap();
        assert_eq!(reader.info().sample_format, sample_format);
        let mut out = [0.; 2];
        assert_eq!(reader.read_at(0, &mut out).unwrap(), 1);
        assert_eq!(out, [-0.5, 0.5]);
    }
}

#[test]
fn extensible_pcm_and_float_require_matching_guid_and_valid_bits() {
    for (tag, samples, expected) in [(1, 0xc000_0000_u32, -0.5), (3, 1.75_f32.to_bits(), 1.75)] {
        let mut fmt = format(0xfffe, 1, 96_000, 32);
        fmt.extend([22, 0, 32, 0, 4, 0, 0, 0]);
        fmt.extend([tag, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]);
        let mut reader =
            WavReader::from_reader(Cursor::new(wave(&fmt, &samples.to_le_bytes()))).unwrap();
        let mut out = [0.0];
        reader.read_at(0, &mut out).unwrap();
        assert_eq!(out, [expected]);
        fmt[18] = 24;
        reject(wave(&fmt, &samples.to_le_bytes()));
        fmt[18] = 32;
        fmt[39] ^= 1;
        reject(wave(&fmt, &samples.to_le_bytes()));
        fmt[16] = 24;
        reject(wave(&fmt, &samples.to_le_bytes()));
    }
}

#[test]
fn non_finite_float_is_reported_at_its_source_frame() {
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let source = float_wave(48_000, 2, [0.0, 0.0, 1.5, -1.5, 0.0, invalid, -2.0, 2.0]);
        let mut reader = WavReader::from_reader(source).unwrap();
        let mut out = [0.0; 2];
        assert!(matches!(
            reader.read_at(2, &mut out),
            Err(WavError::NonFinite {
                frame: 2,
                channel: 1
            })
        ));
        reader.read_at(1, &mut out).unwrap();
        assert_eq!(out, [1.5, -1.5]);
        reader.read_at(3, &mut out).unwrap();
        assert_eq!(out, [-2.0, 2.0]);
    }
}

#[test]
fn rejects_truncated_and_inconsistent_wavs() {
    let fmt = format(1, 2, 48_000, 16);
    let valid = wave(&fmt, &[0; 4]);
    for (offset, bytes) in [
        (4, &[0, 0, 0, 0][..]),
        (4, &[41, 0, 0, 0]),
        (16, &[15, 0, 0, 0]),
        (40, &[6, 0, 0, 0]),
        (20, &[17, 0]),
        (22, &[3, 0]),
        (24, &[55, 0, 0, 0]),
        (28, &[1, 0, 0, 0]),
        (32, &[2, 0]),
    ] {
        let mut damaged = valid.clone();
        damaged[offset..offset + bytes.len()].copy_from_slice(bytes);
        reject(damaged);
    }
    reject(valid[..valid.len() - 1].to_vec());
    reject(wave(&fmt, &[0; 3]));
    reject(wave(&fmt, &[]));
    reject(riff(|wav| {
        append_chunk(wav, b"data", &[0; 4]);
        append_chunk(wav, b"fmt ", &fmt);
    }));
    reject(riff(|wav| {
        append_chunk(wav, b"fmt ", &fmt);
        append_chunk(wav, b"data", &[0; 4]);
        append_chunk(wav, b"data", &[0; 4]);
    }));
    reject(riff(|wav| {
        append_chunk(wav, b"fmt ", &fmt);
        append_chunk(wav, b"fmt ", &fmt);
        append_chunk(wav, b"data", &[0; 4]);
    }));
    reject(riff(|wav| {
        append_chunk(wav, b"fmt ", &fmt);
        append_chunk(wav, b"data", &[0; 4]);
        append_chunk(wav, b"JUNK", &[7]);
        wav.pop();
    }));
}

#[test]
fn a_plain_riff_data_chunk_cannot_use_an_rf64_size_marker() {
    let mut wav = wave(&format(1, 2, 48_000, 16), &[0; 4]);
    wav[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        WavReader::from_reader(Cursor::new(wav)),
        Err(WavError::Unsupported(_))
    ));
}

#[test]
fn probe_reads_the_entire_short_file_without_requiring_a_full_block() {
    for (frames, channels) in [(1, 1_u16), (1_023, 2)] {
        let mut source = NamedTempFile::new().unwrap();
        let samples = float_wave(
            48_000,
            channels,
            std::iter::repeat_n(0.25, frames * usize::from(channels)),
        );
        source.write_all(&samples.into_inner()).unwrap();
        let info = probe(source.path()).unwrap();
        assert_eq!(info.frame_count, frames as u64);
        assert_eq!(info.channels, channels);

        source.as_file_mut().seek(SeekFrom::End(-4)).unwrap();
        source.write_all(&f32::NAN.to_le_bytes()).unwrap();
        let error = probe(source.path()).unwrap_err();
        assert!(matches!(error, WavError::NonFinite { frame, channel }
            if frame == frames as u64 - 1 && channel == usize::from(channels) - 1));
    }
}

#[test]
fn probe_checks_both_ends_but_leaves_the_middle_unscanned() {
    let mut source = NamedTempFile::new().unwrap();
    let data = float_wave(
        48_000,
        1,
        (0..4096).map(|i| if i == 2048 { f32::NAN } else { 0.25 }),
    )
    .into_inner();
    source.write_all(&data).unwrap();
    assert_eq!(probe(source.path()).unwrap().frame_count, 4096);
    source.as_file_mut().seek(SeekFrom::End(-4)).unwrap();
    source.write_all(&f32::INFINITY.to_le_bytes()).unwrap();
    assert!(matches!(
        probe(source.path()),
        Err(WavError::NonFinite {
            frame: 4095,
            channel: 0
        })
    ));
    source.as_file_mut().seek(SeekFrom::Start(44)).unwrap();
    source.write_all(&f32::NAN.to_le_bytes()).unwrap();
    assert!(matches!(
        probe(source.path()),
        Err(WavError::NonFinite {
            frame: 0,
            channel: 0
        })
    ));
}

#[test]
fn reports_unsupported_header_names_and_formats() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        WavReader::open(dir.path()),
        Err(WavError::Unsupported(_))
    ));
    for (header, name) in [
        (*b"fLaC", "FLAC"),
        ([0xff, 0xfb, 0, 0], "MPEG"),
        (*b"RIFX", "RIFX"),
    ] {
        let Err(error) = WavReader::from_reader(Cursor::new(header)) else {
            panic!("unsupported WAV opened")
        };
        let message = error.to_string();
        assert!(
            message.contains(name) && message.contains("PCM") && message.contains("RF64"),
            "{message}"
        );
    }
}

fn rf64_header(fmt: &[u8], data_bytes: u64, sample_count: u64) -> Vec<u8> {
    let mut wav = b"RF64\xff\xff\xff\xffWAVEds64".to_vec();
    wav.extend(28_u32.to_le_bytes());
    wav.extend((56 + fmt.len() as u64 + data_bytes).to_le_bytes());
    wav.extend(data_bytes.to_le_bytes());
    wav.extend(sample_count.to_le_bytes());
    wav.extend([0; 4]);
    append_chunk(&mut wav, b"fmt ", fmt);
    wav.extend(b"data\xff\xff\xff\xff");
    wav
}

#[test]
fn rejects_malformed_rf64_and_validates_sample_count() {
    for sample_count in [0, 2] {
        let mut valid = rf64_header(&format(1, 1, 48_000, 16), 4, sample_count);
        valid.extend([0, 0, 0, 64]);
        let mut reader = WavReader::from_reader(Cursor::new(valid.clone())).unwrap();
        let mut samples = [0.0; 2];
        assert_eq!(reader.read_at(0, &mut samples).unwrap(), 2);
        assert_eq!(samples, [0.0, 0.5]);
        for (offset, replacement) in [
            (4, &[0, 0, 0, 0][..]),
            (12, b"JUNK"),
            (16, &[26, 0, 0, 0]),
            (20, &[0xff; 8]),
            (28, &[0xff; 8]),
            (36, &[3; 8]),
            (44, &[1, 0, 0, 0]),
            (52, &[0xff; 4]),
            (76, &[4, 0, 0, 0]),
        ] {
            let mut invalid = valid.clone();
            invalid[offset..offset + replacement.len()].copy_from_slice(replacement);
            reject(invalid);
        }
    }
}

pub(crate) struct VirtualRf64 {
    header: Vec<u8>,
    len: u64,
    cursor: u64,
    pub(crate) read_bytes: Rc<Cell<usize>>,
    last_seek: Rc<Cell<u64>>,
    patch_at: u64,
    patch: Vec<u8>,
}

impl VirtualRf64 {
    pub(crate) fn pcm(
        rate_hz: u32,
        channels: u16,
        bits: u16,
        frames: u64,
        frame: u64,
        patch: Vec<u8>,
    ) -> Self {
        let frame_bytes = u64::from(channels * bits / 8);
        let data_bytes = frames * frame_bytes;
        let header = rf64_header(&format(1, channels, rate_hz, bits), data_bytes, frames);
        let body = header.len() as u64;
        Self {
            header,
            len: body + data_bytes,
            cursor: 0,
            read_bytes: Rc::default(),
            last_seek: Rc::default(),
            patch_at: body + frame * frame_bytes,
            patch,
        }
    }
}

impl Read for VirtualRf64 {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.len.saturating_sub(self.cursor).min(buf.len() as u64) as usize;
        for (index, byte) in buf[..count].iter_mut().enumerate() {
            let offset = self.cursor + index as u64;
            *byte = self
                .header
                .get(offset as usize)
                .copied()
                .or_else(|| {
                    offset
                        .checked_sub(self.patch_at)
                        .and_then(|offset| self.patch.get(offset as usize).copied())
                })
                .unwrap_or(0);
        }
        self.cursor += count as u64;
        self.read_bytes.set(self.read_bytes.get() + count);
        Ok(count)
    }
}

impl Seek for VirtualRf64 {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let offset = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(offset) => self.len.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.cursor.checked_add_signed(offset),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        self.cursor = offset;
        self.last_seek.set(offset);
        Ok(offset)
    }
}

#[test]
fn seeks_past_four_gibibytes_without_reading_intervening_data() {
    let data_bytes = 1_u64 << 33;
    let frames = data_bytes / 2;
    let source = VirtualRf64::pcm(48_000, 1, 16, frames, frames - 1, vec![0, 64]);
    let read_bytes = Rc::clone(&source.read_bytes);
    let last_seek = Rc::clone(&source.last_seek);
    let mut reader = WavReader::from_reader(source).unwrap();
    assert_eq!(reader.info().container, WavContainer::Rf64);
    assert_eq!(reader.info().frame_count, frames);
    assert!(read_bytes.get() <= 80);
    read_bytes.set(0);
    let mut out = [99.0; 4];
    assert_eq!(reader.read_at(frames - 2, &mut out).unwrap(), 2);
    assert_eq!(last_seek.get(), data_bytes + 76);
    assert_eq!(read_bytes.get(), 4);
    assert_eq!(out, [0.0, 0.5, 99.0, 99.0]);
}

#[test]
fn resamples_a_two_hour_seek_through_virtual_rf64_without_scanning() {
    let input_hz = 96_000;
    let output_hz = 48_000;
    let impulse = 7_200 * u64::from(input_hz);
    let frames = impulse + 1_024;
    let samples = [1_i32 << 30, -(1_i32 << 30)];
    let patch = samples.into_iter().flat_map(i32::to_le_bytes).collect();
    let source = VirtualRf64::pcm(input_hz, 2, 32, frames, impulse, patch);
    let bytes = Rc::clone(&source.read_bytes);
    let seek = Rc::clone(&source.last_seek);
    let wav = WavReader::from_reader(source).unwrap();
    assert_eq!(wav.info().frame_count, frames);
    assert!(bytes.get() <= 80);
    bytes.set(0);

    let mut reader = crate::resample::RateReader::new(wav, output_hz).unwrap();
    let expected = 7_200 * u64::from(output_hz);
    let mut out = [[0.; 2]; 33];
    assert_eq!(reader.read_at(expected - 16, &mut out).unwrap(), out.len());
    assert_eq!(reader.output_frame_count(), frames / 2);
    let (peak_at, &[left, right]) = out
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a[0].abs().total_cmp(&b[0].abs()))
        .unwrap();
    assert!(peak_at.abs_diff(16) <= 1 && left > 0.2 && (left + right).abs() < 1e-5);
    assert!(seek.get() > 1 << 32);
    assert!(bytes.get() < 100 * 1024);
}

fn acid(bpm: f32) -> Vec<u8> {
    let mut body = vec![0; 20];
    body.extend(bpm.to_le_bytes());
    body
}

fn with_chunks(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    riff(|wav| {
        append_chunk(wav, b"fmt ", &format(1, 1, 48_000, 16));
        for (id, body) in chunks {
            append_chunk(wav, id, body);
        }
        append_chunk(wav, b"data", &[0; 4]);
    })
}

fn acid_tempo(chunks: &[(&[u8; 4], Vec<u8>)]) -> Option<u64> {
    let reader = WavReader::from_reader(Cursor::new(with_chunks(chunks))).unwrap();
    reader.info().acid_nano_bpm
}

#[test]
fn tempo_map_reads_the_tempo_of_an_acid_header() {
    assert_eq!(acid_tempo(&[(b"acid", acid(120.0))]), Some(120_000_000_000));
    assert_eq!(acid_tempo(&[(b"acid", acid(92.5))]), Some(92_500_000_000));
    // A longer odd-sized chunk keeps the tempo offset and the following chunks aligned.
    let mut long = acid(65_535.0);
    long.push(7);
    assert_eq!(acid_tempo(&[(b"acid", long)]), Some(65_535_000_000_000));
    assert_eq!(acid_tempo(&[]), None);
}

#[test]
fn tempo_map_ignores_short_repeated_and_out_of_range_acid_tempos() {
    for bpm in [0.0, 0.5, -120.0, 65_536.0, f32::NAN, f32::INFINITY] {
        assert_eq!(acid_tempo(&[(b"acid", acid(bpm))]), None, "{bpm}");
    }
    assert_eq!(acid_tempo(&[(b"acid", acid(120.0)[..23].to_vec())]), None);
    let twice = [(b"acid", acid(120.0)), (b"acid", acid(120.0))];
    assert_eq!(acid_tempo(&twice), None);
    let thrice = [
        (b"acid", Vec::new()),
        (b"acid", acid(120.0)),
        (b"acid", acid(120.0)),
    ];
    assert_eq!(acid_tempo(&thrice), None);
}

#[test]
fn tempo_map_keeps_rejecting_an_acid_chunk_past_the_riff_bounds() {
    let mut wav = with_chunks(&[(b"acid", acid(120.0))]);
    let at = wav.windows(4).position(|id| id == b"acid").unwrap();
    wav[at + 4..at + 8].copy_from_slice(&1_000_u32.to_le_bytes());
    reject(wav);
}
