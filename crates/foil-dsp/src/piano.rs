//! Sample-free piano synthesis for scheduled and live mono playback.

use std::f64::consts::{LOG2_E, TAU};
use std::num::NonZeroU32;

pub const MAX_VOICES: usize = 64;
const CHANNELS: usize = 16;
const PITCHES: usize = 128;
const PEAK_LIMIT: f32 = 0.12;
const OVERTONES: [f32; 3] = [0.45, 0.2, 0.1];
const VOICE_SCALE: f32 = PEAK_LIMIT / (1.0 + OVERTONES[0] + OVERTONES[1] + OVERTONES[2]);
const WAVE_BITS: u32 = 11;
const WAVE_STEPS: usize = 1 << WAVE_BITS;
const DECAY_STEPS: usize = 256;

/// Whether a well-formed MIDI CC number has an audible piano implementation.
pub const fn supports_cc(controller: u8) -> bool {
    matches!(controller, 7 | 11 | 64 | 120 | 123)
}

/// Immutable synthesis tables. Prepare on the control thread and share among instruments
/// at the same output sample rate. Rendering does not allocate or update the tables.
pub struct Piano {
    waves: Box<Waves>,
    tunings: [Tuning; PITCHES],
    attack_frames: u64,
    release_frames: u64,
    attack_step: f32,
    release_step: f32,
    clip_fade_step: f32,
    decay_octaves_per_frame: [f64; 2],
}

struct Waves {
    fundamental: [f32; WAVE_STEPS + 1],
    // Each row includes one more partial, so each pitch needs at most two lookups.
    upper: [[f32; WAVE_STEPS + 1]; OVERTONES.len()],
    decay: [f32; DECAY_STEPS + 1],
}

struct Tuning {
    // One full turn wraps at 2^64. Integer phase makes seeking and incrementing exact.
    turns_per_frame: u64,
    partials: usize,
}

impl Piano {
    pub fn new(rate_hz: NonZeroU32) -> Self {
        let rate = f64::from(rate_hz.get());
        let mut waves = Box::new(Waves {
            fundamental: [0.0; WAVE_STEPS + 1],
            upper: [[0.0; WAVE_STEPS + 1]; OVERTONES.len()],
            decay: std::array::from_fn(|point| (-(point as f32) / DECAY_STEPS as f32).exp2()),
        });
        for point in 0..WAVE_STEPS {
            let phase = TAU * point as f64 / WAVE_STEPS as f64;
            waves.fundamental[point] = phase.sin() as f32;
            let mut upper = 0.0;
            for (index, weight) in OVERTONES.into_iter().enumerate() {
                upper += weight * (phase * (index + 2) as f64).sin() as f32;
                waves.upper[index][point] = upper;
            }
        }
        // Wave tables include a copy of phase zero at the next turn for interpolation.
        let tunings = std::array::from_fn(|pitch| {
            let hz = 440.0 * ((pitch as f64 - 69.0) / 12.0).exp2();
            let partials = (1..=4)
                .take_while(|&partial| hz * f64::from(partial) < rate / 2.0)
                .count();
            Tuning {
                turns_per_frame: if partials == 0 {
                    0
                } else {
                    (hz / rate * (1_u128 << 64) as f64).round() as u64
                },
                partials,
            }
        });
        let frames = |ms: u64| ((u64::from(rate_hz.get()) * ms + 500) / 1_000).max(1);
        let attack_frames = frames(3);
        let release_frames = frames(80);
        Self {
            waves,
            tunings,
            attack_frames,
            release_frames,
            attack_step: 1.0 / attack_frames as f32,
            release_step: 1.0 / release_frames as f32,
            clip_fade_step: 1.0 / (attack_frames - 1).max(1) as f32,
            decay_octaves_per_frame: [LOG2_E / (2.0 * rate), LOG2_E / (0.7 * rate)],
        }
    }

    /// Add one scheduled note to the output, starting at an absolute output frame.
    /// Use a constant `channel_gain` in 0–1 for a span, splitting at any CC7/11 changes.
    /// `clip_end` is exclusive; only tails that would continue beyond it are faded.
    pub fn render_voice_add(
        &self,
        voice: &Voice,
        start_frame: u64,
        output: &mut [f32],
        channel_gain: f32,
        clip_end: Option<u64>,
    ) {
        let tuning = &self.tunings[usize::from(voice.pitch)];
        if voice.velocity == 0 || tuning.partials == 0 || channel_gain == 0.0 {
            return;
        }
        let first_frame = start_frame.max(voice.onset_frame);
        let voice_end = voice.end_frame(self);
        let end_frame = voice_end.min(clip_end.unwrap_or(u64::MAX));
        let end = end_frame
            .saturating_sub(start_frame)
            .min(output.len() as u64);
        let first = first_frame - start_frame;
        if first >= end {
            return;
        }
        let velocity = f32::from(voice.velocity) / 127.0;
        let level = VOICE_SCALE * velocity * channel_gain;
        let upper = tuning
            .partials
            .checked_sub(2)
            .map(|row| &self.waves.upper[row]);
        let release = voice
            .release_frame
            .filter(|&at| at < start_frame + end)
            .map(|at| {
                (
                    at,
                    self.levels(at - voice.onset_frame, level, velocity, upper.is_some()),
                )
            });
        let fade_last_frame = (end_frame < voice_end).then_some(end_frame - 1);
        let mut phase = (first_frame - voice.onset_frame).wrapping_mul(tuning.turns_per_frame);
        for (offset, sample) in output[first as usize..end as usize].iter_mut().enumerate() {
            let frame = first_frame + offset as u64;
            let (levels, release_gain) = match release {
                Some((at, levels)) if frame >= at => {
                    (levels, 1.0 - (frame - at) as f32 * self.release_step)
                }
                _ => (
                    self.levels(frame - voice.onset_frame, level, velocity, upper.is_some()),
                    1.0,
                ),
            };
            let fade_gain = fade_last_frame.map_or(1.0, |last| {
                ((last - frame) as f32 * self.clip_fade_step).min(1.0)
            });
            let position = phase >> (64 - WAVE_BITS - 24);
            let index = (position >> 24) as usize;
            let fraction = (position & ((1 << 24) - 1)) as f32 / (1 << 24) as f32;
            let mut value = levels[0] * interpolate(&self.waves.fundamental, index, fraction);
            if let Some(table) = upper {
                value += levels[1] * interpolate(table, index, fraction);
            }
            *sample += value * release_gain * fade_gain;
            phase = phase.wrapping_add(tuning.turns_per_frame);
        }
    }

    fn levels(&self, age: u64, level: f32, brightness: f32, has_upper: bool) -> [f32; 2] {
        let level = level * (age.min(self.attack_frames) as f32 * self.attack_step);
        let fundamental = level * self.decay(age, self.decay_octaves_per_frame[0]);
        let upper = if has_upper {
            level * brightness * self.decay(age, self.decay_octaves_per_frame[1])
        } else {
            0.0
        };
        [fundamental, upper]
    }

    fn decay(&self, age: u64, octaves_per_frame: f64) -> f32 {
        let octaves = age as f64 * octaves_per_frame;
        // Decompose into a lookup within one octave and an exact power of two.
        // Below this level there is no audible signal, and no need for subnormals.
        if octaves >= 126.0 {
            return 0.0;
        }
        let whole = octaves as u32;
        let fraction = (octaves - f64::from(whole)) * DECAY_STEPS as f64;
        let index = fraction as usize;
        interpolate(&self.waves.decay, index, (fraction - index as f64) as f32)
            * f32::from_bits((127 - whole) << 23)
    }
}

fn interpolate(table: &[f32], index: usize, fraction: f32) -> f32 {
    let sample = table[index];
    sample + (table[index + 1] - sample) * fraction
}

/// One note on the same absolute frame clock as the renderer. A score can store this
/// after resolving note-off, sustain and hard stops without storing any PCM.
#[derive(Clone, Copy)]
pub struct Voice {
    onset_frame: u64,
    release_frame: Option<u64>,
    stop_frame: u64,
    pitch: u8,
    velocity: u8,
}

impl Voice {
    const SILENT: Self = Self {
        onset_frame: 0,
        release_frame: None,
        stop_frame: 0,
        pitch: 0,
        velocity: 0,
    };

    /// MIDI pitch 0–127, velocity 1–127. A zero-velocity MIDI note-on is a note-off.
    pub fn new(pitch: u8, velocity: u8, onset_frame: u64) -> Option<Self> {
        (pitch < 128 && (1..=127).contains(&velocity)).then_some(Self {
            onset_frame,
            release_frame: None,
            stop_frame: u64::MAX,
            pitch,
            velocity,
        })
    }

    /// Set the actual release after sustain processing, not the time the key was lifted.
    pub fn release_at(&mut self, frame: u64) {
        self.release_frame = Some(frame.max(self.onset_frame));
    }

    /// Truncate without a fade (e.g. voice stealing or CC120).
    pub fn stop_at(&mut self, frame: u64) {
        self.stop_frame = frame;
    }

    /// Prefer the longest-releasing voice, then the oldest onset in caller order.
    pub const fn steal_priority(&self) -> (bool, Option<u64>) {
        (self.release_frame.is_none(), self.release_frame)
    }

    /// Exclusive end for building a score's interval index, before clip-end truncation.
    pub fn end_frame(&self, piano: &Piano) -> u64 {
        self.stop_frame.min(
            self.release_frame
                .map_or(u64::MAX, |frame| frame.saturating_add(piano.release_frames)),
        )
    }
}

/// Fixed-capacity live piano, with MIDI state independent for each channel. Events
/// take effect before the given absolute frame is rendered. Split output at event
/// offsets, apply events in order at each boundary, then render the next span.
pub struct VoiceBank {
    voices: [Voice; MAX_VOICES],
    slots: [Slot; MAX_VOICES],
    channels: [Channel; CHANNELS * 2],
    next_order: u64,
}

#[derive(Clone, Copy)]
struct Slot {
    order: u64,
    layer: u64,
    channel: u8,
    key_down: bool,
}

#[derive(Clone, Copy)]
struct Channel {
    sustain: bool,
    volume: u8,
    expression: u8,
    gain: f32,
}

impl Channel {
    const DEFAULT: Self = Self {
        sustain: false,
        volume: 127,
        expression: 127,
        gain: 1.0,
    };
}

impl Default for VoiceBank {
    fn default() -> Self {
        Self {
            voices: [Voice::SILENT; MAX_VOICES],
            slots: [Slot {
                order: 0,
                layer: 0,
                channel: 0,
                key_down: false,
            }; MAX_VOICES],
            channels: [Channel::DEFAULT; CHANNELS * 2],
            next_order: 0,
        }
    }
}

impl VoiceBank {
    /// Apply a MIDI note-on; velocity zero is a note-off. Returns false for invalid data.
    pub fn note_on(
        &mut self,
        piano: &Piano,
        frame: u64,
        channel: u8,
        pitch: u8,
        velocity: u8,
    ) -> bool {
        usize::from(channel) < CHANNELS
            && self.note_on_lane(piano, frame, channel, 0, pitch, velocity)
    }

    /// Overdubs share the instrument's voice budget but cannot release the
    /// performer's keys. Match overlapping notes FIFO within each recorded pass.
    pub fn overdub(&mut self, piano: &Piano, frame: u64, layer: u64, [status, a, b]: [u8; 3]) {
        let channel = (status & 15) + CHANNELS as u8;
        match status & 0xf0 {
            0x80 => self.note_off_lane(frame, channel, layer, a),
            0x90 => {
                self.note_on_lane(piano, frame, channel, layer, a, b);
            }
            0xb0 => {
                self.control_change_lane(frame, channel, a, b);
            }
            _ => {}
        }
    }

    fn note_on_lane(
        &mut self,
        piano: &Piano,
        frame: u64,
        channel: u8,
        layer: u64,
        pitch: u8,
        velocity: u8,
    ) -> bool {
        if usize::from(pitch) >= PITCHES {
            return false;
        }
        if velocity == 0 {
            self.note_off_lane(frame, channel, layer, pitch);
            return true;
        }
        let Some(voice) = Voice::new(pitch, velocity, frame) else {
            return false;
        };
        let slot = self
            .voices
            .iter()
            .position(|voice| frame >= voice.end_frame(piano))
            .unwrap_or_else(|| {
                (0..MAX_VOICES)
                    .min_by_key(|&slot| {
                        (self.voices[slot].steal_priority(), self.slots[slot].order)
                    })
                    .unwrap_or(0)
            });
        self.voices[slot] = voice;
        self.slots[slot] = Slot {
            order: self.next_order,
            layer,
            channel,
            key_down: true,
        };
        self.next_order += 1;
        true
    }

    /// Lift the oldest still-held matching voice (FIFO for repeated pitches).
    pub fn note_off(&mut self, frame: u64, channel: u8, pitch: u8) {
        if usize::from(channel) < CHANNELS {
            self.note_off_lane(frame, channel, 0, pitch);
        }
    }

    fn note_off_lane(&mut self, frame: u64, channel: u8, layer: u64, pitch: u8) {
        if let Some((index, _)) = self
            .slots
            .iter()
            .enumerate()
            .filter(|(index, slot)| {
                slot.key_down
                    && slot.channel == channel
                    && slot.layer == layer
                    && self.voices[*index].pitch == pitch
            })
            .min_by_key(|(_, slot)| slot.order)
        {
            self.lift_key(index, frame);
        }
    }

    /// Apply a supported controller to one channel; false for unsupported or invalid data.
    pub fn control_change(&mut self, frame: u64, channel: u8, controller: u8, value: u8) -> bool {
        usize::from(channel) < CHANNELS
            && self.control_change_lane(frame, channel, controller, value)
    }

    fn control_change_lane(&mut self, frame: u64, channel: u8, controller: u8, value: u8) -> bool {
        let state = &mut self.channels[usize::from(channel)];
        if value > 127 {
            return false;
        }
        match controller {
            7 | 11 => {
                if controller == 7 {
                    state.volume = value;
                } else {
                    state.expression = value;
                }
                state.gain =
                    (f32::from(state.volume) * f32::from(state.expression)) / (127.0 * 127.0);
            }
            64 => {
                let sustain = value >= 64;
                if state.sustain && !sustain {
                    for (voice, slot) in self.voices.iter_mut().zip(self.slots.iter()) {
                        if voice.velocity != 0
                            && slot.channel == channel
                            && !slot.key_down
                            && voice.release_frame.is_none()
                        {
                            voice.release_at(frame);
                        }
                    }
                }
                state.sustain = sustain;
            }
            120 => {
                for (voice, slot) in self.voices.iter_mut().zip(self.slots.iter_mut()) {
                    if slot.channel == channel {
                        *voice = Voice::SILENT;
                        slot.key_down = false;
                    }
                }
            }
            123 => {
                for index in 0..MAX_VOICES {
                    if self.slots[index].channel == channel && self.slots[index].key_down {
                        self.lift_key(index, frame);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// Silence all notes and reset controllers and pedal state, e.g. on Panic.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Clear the performer without cancelling previously committed overdubs.
    pub fn clear_live(&mut self) {
        for (voice, slot) in self.voices.iter_mut().zip(&mut self.slots) {
            if usize::from(slot.channel) < CHANNELS {
                *voice = Voice::SILENT;
                slot.key_down = false;
            }
        }
        self.channels[..CHANNELS].fill(Channel::DEFAULT);
    }

    /// Mix the current live voices into a mono span with no intervening events.
    /// The bank and `piano` must stay on the same frame clock/sample rate.
    pub fn render_add(&self, piano: &Piano, start_frame: u64, output: &mut [f32]) {
        for (voice, slot) in self.voices.iter().zip(self.slots.iter()) {
            piano.render_voice_add(
                voice,
                start_frame,
                output,
                self.channels[usize::from(slot.channel)].gain,
                None,
            );
        }
    }

    fn lift_key(&mut self, index: usize, frame: u64) {
        let slot = &mut self.slots[index];
        slot.key_down = false;
        if !self.channels[usize::from(slot.channel)].sustain {
            self.voices[index].release_at(frame);
        }
    }
}

#[cfg(test)]
mod tests;
