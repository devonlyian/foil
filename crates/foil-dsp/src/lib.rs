//! WAV I/O, FLAC and MP3 decoding, sample-rate conversion, waveform peaks, loudness, metronome, piano synthesis, effects, spectrum, time stretching, pitch shifting, key and beat detection, mix analysis, and masking between channels.

pub mod analysis;
pub mod beats;
pub mod click;
pub mod decode;
pub mod dynamics;
pub mod equalizer;
pub mod key;
pub mod loudness;
pub mod masking;
pub mod peaks;
pub mod piano;
pub mod pitch;
pub mod resample;
pub mod spatial;
pub mod spectrum;
pub mod stretch;
pub mod transpose;
pub mod wav;

#[cfg(test)]
mod test_wav;
