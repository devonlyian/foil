use std::io::Cursor;

use super::*;
use crate::wav::WavReader;

const RATE: u32 = 48_000;

#[test]
fn records_mono_and_stereo_in_multiple_writes_and_matches_export_bytes() {
    for channels in [1, 2] {
        for frames in [1, 257] {
            let samples = (0..frames * usize::from(channels))
                .map(|sample| sample as f32 / 128.0 - 1.0)
                .collect::<Vec<_>>();
            let mut writer = RecordingWriter::new(Cursor::new(Vec::new()), RATE, channels).unwrap();
            for chunk in samples.chunks(63 * usize::from(channels)) {
                writer.write_interleaved(chunk).unwrap();
            }
            let bytes = writer.finish().unwrap().into_inner();
            let mut reader = WavReader::from_reader(Cursor::new(&bytes)).unwrap();
            let info = *reader.info();
            assert_eq!(info.channels, channels);
            assert_eq!(info.frame_count, frames as u64);
            assert_eq!(info.data_offset_bytes, 58);
            assert_eq!(info.sample_format, SampleFormat::Float32);
            let mut read = vec![0.0; samples.len()];
            assert_eq!(reader.read_at(0, &mut read).unwrap(), frames);
            assert_eq!(read, samples);
            if channels == 2 {
                let mut export = WavWriter::new(
                    Vec::new(),
                    WavSpec {
                        sample_rate_hz: RATE,
                        sample_format: SampleFormat::Float32,
                        frame_count: frames as u64,
                    },
                )
                .unwrap();
                export.write_frames(samples.as_chunks().0).unwrap();
                assert_eq!(export.finish().unwrap(), bytes);
            }
        }
    }
}

#[test]
fn rejects_misalignment_nonfinite_and_empty_without_writing_an_invalid_block() {
    let mut writer = RecordingWriter::new(Cursor::new(Vec::new()), RATE, 2).unwrap();
    assert!(matches!(
        writer.write_interleaved(&[0.0]),
        Err(WavError::UnalignedBuffer)
    ));
    assert!(matches!(
        writer.write_interleaved(&[0.0, 0.0, 0.0, f32::NAN]),
        Err(WavError::NonFinite {
            frame: 1,
            channel: 1
        })
    ));
    assert!(matches!(writer.finish(), Err(WavError::Invalid(_))));
}

#[test]
fn patches_exactly_the_riff_boundary_without_a_giant_allocation() {
    for channels in [1, 2] {
        let max = (u64::from(u32::MAX) - 50) / (4 * u64::from(channels));
        assert_eq!(recording_max_frames(channels).unwrap(), max);
        let mut writer = RecordingWriter::new(VirtualFile::default(), RATE, channels).unwrap();
        let frame_bytes = 4 * u64::from(channels);
        writer.written_frames = max - 1;
        writer.sink.position = 58 + (max - 1) * frame_bytes;
        writer.sink.len = writer.sink.position;
        writer
            .write_interleaved(&[0.0; 2][..usize::from(channels)])
            .unwrap();
        assert!(matches!(
            writer.write_interleaved(&[0.0; 2][..usize::from(channels)]),
            Err(WavError::Overflow(_))
        ));
        let mut file = writer.finish().unwrap();
        assert_eq!(file.len, 58 + max * frame_bytes);
        assert_eq!(
            recording_frames(&mut file, RATE, channels, true).unwrap(),
            max
        );
        file.len += frame_bytes;
        assert!(recording_frames(&mut file, RATE, channels, false).is_err());
    }
}

#[test]
fn short_or_zero_writes_and_flush_failures_do_not_finalize_bad_data() {
    let mut writer = RecordingWriter::new(VirtualFile::default(), RATE, 2).unwrap();
    writer.sink.stop_after = Some(58 + 10);
    assert!(
        matches!(writer.write_interleaved(&[0.25; 4]), Err(WavError::Write(error)) if error.kind() == io::ErrorKind::WriteZero)
    );
    assert_eq!(
        recording_frames(&mut writer.sink, RATE, 2, false).unwrap(),
        1
    );
    assert!(matches!(writer.finish(), Err(WavError::Invalid(_))));

    let mut writer = RecordingWriter::new(VirtualFile::default(), RATE, 1).unwrap();
    writer.write_interleaved(&[0.25]).unwrap();
    writer.sink.flush_fails = true;
    assert!(matches!(writer.finish(), Err(WavError::Write(_))));
}

#[test]
fn repairs_only_lengths_and_preserves_source_and_frame_bytes() {
    let mut writer = RecordingWriter::new(Cursor::new(Vec::new()), RATE, 2).unwrap();
    writer
        .write_interleaved(&[-0.25, 0.0, 0.5, -0.0, 0.75, -1.0])
        .unwrap();
    let mut original = writer.sink.into_inner();
    original.extend([1, 2, 3]);
    original[46..50].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut source = Cursor::new(original.clone());
    assert_eq!(recording_frames(&mut source, RATE, 2, false).unwrap(), 3);
    assert!(recording_frames(&mut source, RATE, 2, true).is_err());
    let mut copy = Vec::new();
    copy_recording_prefix(&mut source, &mut copy, RATE, 2, 2).unwrap();
    assert_eq!(source.into_inner(), original);
    assert_eq!(&copy[58..], &original[58..74]);
    let info = *WavReader::from_reader(Cursor::new(copy)).unwrap().info();
    assert_eq!((info.channels, info.frame_count), (2, 2));
    original[50] = b'x';
    assert!(recording_frames(&mut Cursor::new(original), RATE, 2, false).is_err());
}

struct VirtualFile {
    header: [u8; 58],
    position: u64,
    len: u64,
    stop_after: Option<u64>,
    flush_fails: bool,
}

impl Default for VirtualFile {
    fn default() -> Self {
        Self {
            header: [0; 58],
            position: 0,
            len: 0,
            stop_after: None,
            flush_fails: false,
        }
    }
}

impl Seek for VirtualFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.position = match position {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::other("invalid mock seek"))?;
        Ok(self.position)
    }
}

impl Write for VirtualFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = bytes.len().min(
            self.stop_after
                .unwrap_or(u64::MAX)
                .saturating_sub(self.position) as usize,
        );
        let in_header = (58_u64.saturating_sub(self.position) as usize).min(written);
        if in_header != 0 {
            let start = self.position as usize;
            self.header[start..start + in_header].copy_from_slice(&bytes[..in_header]);
        }
        self.position += written as u64;
        self.len = self.len.max(self.position);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.flush_fails {
            Err(io::Error::other("flush failed"))
        } else {
            Ok(())
        }
    }
}

impl Read for VirtualFile {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = bytes
            .len()
            .min(self.len.saturating_sub(self.position) as usize);
        let in_header = (58_u64.saturating_sub(self.position) as usize).min(read);
        if in_header != 0 {
            let start = self.position as usize;
            bytes[..in_header].copy_from_slice(&self.header[start..start + in_header]);
        }
        bytes[in_header..read].fill(0);
        self.position += read as u64;
        Ok(read)
    }
}
