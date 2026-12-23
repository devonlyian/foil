//! WAV I/O, sample-rate conversion, waveform peaks, loudness, metronome, and piano synthesis.

pub mod click;
pub mod equalizer;
pub mod loudness;
pub mod peaks;
pub mod piano;
pub mod resample;
pub mod wav;

#[cfg(test)]
mod test_wav;
