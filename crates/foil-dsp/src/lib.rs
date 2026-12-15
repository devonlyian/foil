//! Disk-backed WAV decoding, sample-rate conversion, and waveform peaks.

pub mod peaks;
pub mod resample;
pub mod wav;

#[cfg(test)]
mod test_wav;
