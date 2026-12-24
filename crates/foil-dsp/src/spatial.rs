//! Stereo effects built on delay lines.

mod echo;
mod reverb;
#[cfg(test)]
mod tests;

use std::f32::consts::TAU;

pub use echo::{ECHO_LIMIT_SECONDS, Echo, EchoSettings};
pub use reverb::{Reverb, ReverbSettings};

/// How long a moved read position takes to crossfade to its new place.
const FADE_SECONDS: f32 = 0.03;

/// The last `longest + 1` frames of `N` lanes.
struct Line<const N: usize> {
    frames: Vec<[f32; N]>,
    at: usize,
    valid: usize,
}

impl<const N: usize> Line<N> {
    fn new(longest: usize) -> Self {
        // Writing the zeros touches every page now. `vec![0; n]` leaves that to the audio thread.
        let mut frames = Vec::with_capacity(longest + 1);
        frames.resize(longest + 1, [0.0; N]);
        Self {
            frames,
            at: 0,
            valid: 0,
        }
    }

    /// Stores a frame, with values too small to hear as zero before they turn denormal.
    #[inline]
    fn push(&mut self, frame: [f32; N]) {
        self.frames[self.at] = frame.map(audible);
        self.at += 1;
        if self.at == self.frames.len() {
            self.at = 0;
        }
        self.valid = (self.valid + 1).min(self.frames.len());
    }

    /// The lane as it was `back` frames before the last one pushed.
    #[inline]
    fn read(&self, back: usize, lane: usize) -> f32 {
        if back >= self.valid {
            return 0.0;
        }
        let newest = self.at + self.frames.len() - 1;
        let index = newest - back;
        self.frames[if index >= self.frames.len() {
            index - self.frames.len()
        } else {
            index
        }][lane]
    }

    /// Forgets the frames without clearing them, so it takes no time on the audio thread.
    fn reset(&mut self) {
        self.at = 0;
        self.valid = 0;
    }
}

/// Read distances in frames. A move crossfades between two places, so the pitch never bends.
struct Tap<const N: usize> {
    from: [f32; N],
    to: [f32; N],
    wanted: [f32; N],
    /// The share of `to` in what is heard.
    weight: f32,
    step: f32,
}

impl<const N: usize> Tap<N> {
    fn new(rate_hz: f32) -> Self {
        Self {
            from: [0.0; N],
            to: [0.0; N],
            wanted: [0.0; N],
            weight: 1.0,
            step: (FADE_SECONDS * rate_hz).recip(),
        }
    }

    /// `jump` skips the fade, for a line that holds nothing yet.
    fn set(&mut self, wanted: [f32; N], jump: bool) {
        self.wanted = wanted;
        if jump {
            self.from = wanted;
            self.to = wanted;
            self.weight = 1.0;
        }
    }

    /// Moves on by one frame. A distance that arrives during a fade waits for its end.
    #[inline]
    fn advance(&mut self) {
        if self.weight == 1.0 {
            if self.wanted == self.to {
                return;
            }
            self.from = self.to;
            self.to = self.wanted;
            self.weight = 0.0;
        }
        self.weight = (self.weight + self.step).min(1.0);
    }

    /// What `at` returns for the distance of `lane`, crossfaded.
    #[inline]
    fn read(&self, lane: usize, at: impl Fn(f32) -> f32) -> f32 {
        let to = at(self.to[lane]);
        if self.weight == 1.0 {
            return to;
        }
        let from = at(self.from[lane]);
        from + (to - from) * self.weight
    }
}

#[inline]
fn audible(value: f32) -> f32 {
    if value.abs() < 1e-20 { 0.0 } else { value }
}

/// The coefficient of a one-pole low-pass at `hz`.
fn one_pole(hz: f32, rate_hz: f32) -> f32 {
    1.0 - (-TAU * hz / rate_hz).exp()
}

/// An equal-power mix: 0 % is the input alone and 100 % has none of it.
#[inline]
fn mix(dry: f32, wet: f32, percent: f32) -> f32 {
    let share = percent / 100.0;
    dry * (1.0 - share).sqrt() + wet * share.sqrt()
}
