//! WAV I/O, sample-rate conversion, waveform peaks, and metronome sounds.

pub mod click;
pub mod peaks;
pub mod resample;
pub mod wav;

#[cfg(test)]
mod test_wav;
