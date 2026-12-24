use std::{ops::Range, sync::Arc};

use foil_dsp::piano::{MAX_VOICES, Piano, Voice, supports_cc};
use foil_project::{
    session::midi::{MidiPhrase, effective_velocity},
    time::TempoMap,
};

use crate::frame_at;

#[derive(Debug, PartialEq)]
pub(crate) struct MidiScore {
    pub phrase: Arc<MidiPhrase>,
    pub start_pulse: u64,
    pub tempo: TempoMap,
    pub velocity_percent: u16,
}

impl MidiScore {
    pub(crate) fn frame_at_pulse(&self, pulse: u64, rate_hz: u32) -> u64 {
        let time = self
            .tempo
            .time_at_pulse(self.start_pulse + pulse)
            .expect("the session validates the clip's absolute pulse range");
        frame_at(time.ticks(), rate_hz)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Event {
    Off(usize),
    Control(usize),
    On(usize),
}

struct Note {
    start: u64,
    end: u64,
    subtree_end: u64,
    channel: usize,
    voice: Voice,
}

#[derive(Clone, Copy)]
struct Active {
    ix: usize,
    held: bool,
}

struct Channel {
    sustain: bool,
    volume: u8,
    expression: u8,
    gains: Vec<(u64, f32)>,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            sustain: false,
            volume: 127,
            expression: 127,
            gains: Vec::new(),
        }
    }
}

impl Channel {
    fn set_gain(&mut self, at: u64) {
        let gain = (f32::from(self.volume) * f32::from(self.expression)) / (127.0 * 127.0);
        if let Some(last) = self.gains.last_mut() {
            if last.0 == at {
                last.1 = gain;
                return;
            }
            if last.1 == gain {
                return;
            }
        } else if gain == 1.0 {
            return;
        }
        self.gains.push((at, gain));
    }
}

pub(crate) struct PreparedScore {
    notes: Vec<Note>,
    gains: [Vec<(u64, f32)>; 16],
    clip_end: u64,
}

impl PreparedScore {
    pub fn prepare(
        score: &MidiScore,
        piano: &Piano,
        rate_hz: u32,
        clip_end: u64,
        wanted: &impl Fn() -> bool,
    ) -> Option<Self> {
        let to_frame = |pulse| score.frame_at_pulse(pulse, rate_hz);
        let notes = score.phrase.notes();
        let cc = score.phrase.cc();
        let mut events = Vec::with_capacity(notes.len() * 2 + cc.len());
        let mut scheduled = Vec::with_capacity(notes.len());
        for (i, note) in notes.iter().enumerate() {
            if i & 1023 == 0 && !wanted() {
                return None;
            }
            let end_pulse = note.start_pulse + note.duration_pulses;
            let start = to_frame(note.start_pulse);
            if start == to_frame(end_pulse) {
                continue;
            }
            let voice = Voice::new(
                note.pitch,
                effective_velocity(note.velocity, score.velocity_percent),
                start,
            )
            .expect("the session validates MIDI pitches and velocities");
            let ix = scheduled.len();
            scheduled.push(Note {
                start,
                end: 0,
                subtree_end: 0,
                channel: usize::from(note.channel),
                voice,
            });
            events.push((note.start_pulse, Event::On(ix)));
            events.push((end_pulse, Event::Off(ix)));
        }
        for (ix, point) in cc.iter().enumerate() {
            if ix & 1023 == 0 && !wanted() {
                return None;
            }
            if supports_cc(point.controller) {
                events.push((point.pulse, Event::Control(ix)));
            }
        }
        events.sort_unstable();

        let mut channels: [Channel; 16] = std::array::from_fn(|_| Channel::default());
        let mut active: [Option<Active>; MAX_VOICES] = [None; MAX_VOICES];
        let mut pulse_frame = (u64::MAX, 0);
        for (i, (pulse, event)) in events.into_iter().enumerate() {
            if i & 1023 == 0 && !wanted() {
                return None;
            }
            if pulse != pulse_frame.0 {
                pulse_frame = (pulse, to_frame(pulse));
            }
            let at = pulse_frame.1;
            match event {
                Event::On(ix) => {
                    let slot = active.iter_mut().find(|slot| {
                        slot.is_none_or(|voice| scheduled[voice.ix].voice.end_frame(piano) <= at)
                    });
                    let slot = match slot {
                        Some(slot) => slot,
                        None => active
                            .iter_mut()
                            .min_by_key(|slot| {
                                let voice = slot.expect("all voice slots are occupied");
                                (scheduled[voice.ix].voice.steal_priority(), voice.ix)
                            })
                            .expect("the voice bank has slots"),
                    };
                    if let Some(stolen) = slot.replace(Active { ix, held: true }) {
                        scheduled[stolen.ix].voice.stop_at(at);
                    }
                }
                Event::Off(ix) => {
                    if let Some(slot) = active
                        .iter_mut()
                        .flatten()
                        .find(|slot| slot.ix == ix && slot.held)
                    {
                        slot.held = false;
                        let note = &mut scheduled[ix];
                        if !channels[note.channel].sustain {
                            note.voice.release_at(at);
                        }
                    }
                }
                Event::Control(ix) => {
                    let point = &cc[ix];
                    let channel = usize::from(point.channel);
                    let state = &mut channels[channel];
                    match point.controller {
                        7 | 11 => {
                            if point.controller == 7 {
                                state.volume = point.value;
                            } else {
                                state.expression = point.value;
                            }
                            state.set_gain(at);
                        }
                        64 => {
                            let sustain = point.value >= 64;
                            if state.sustain && !sustain {
                                for slot in active.iter().flatten().filter(|slot| !slot.held) {
                                    let note = &mut scheduled[slot.ix];
                                    if note.channel == channel && note.voice.steal_priority().0 {
                                        note.voice.release_at(at);
                                    }
                                }
                            }
                            state.sustain = sustain;
                        }
                        120 => {
                            for slot in &mut active {
                                if let Some(voice) =
                                    slot.filter(|voice| scheduled[voice.ix].channel == channel)
                                {
                                    scheduled[voice.ix].voice.stop_at(at);
                                    *slot = None;
                                }
                            }
                        }
                        123 => {
                            for slot in active.iter_mut().flatten().filter(|slot| slot.held) {
                                let note = &mut scheduled[slot.ix];
                                if note.channel == channel {
                                    slot.held = false;
                                    if !state.sustain {
                                        note.voice.release_at(at);
                                    }
                                }
                            }
                        }
                        _ => unreachable!("unsupported piano controls were excluded"),
                    }
                }
            }
        }
        for note in &mut scheduled {
            note.end = note.voice.end_frame(piano).min(clip_end);
        }
        scheduled.retain(|note| note.end > note.start);
        index(&mut scheduled);
        Some(Self {
            notes: scheduled,
            gains: channels.map(|channel| channel.gains),
            clip_end,
        })
    }

    pub fn render(&self, piano: &Piano, first: u64, output: &mut [f32]) {
        self.render_subtree(
            &self.notes,
            piano,
            &(first..first + output.len() as u64),
            output,
        );
    }

    fn render_subtree(
        &self,
        notes: &[Note],
        piano: &Piano,
        range: &Range<u64>,
        output: &mut [f32],
    ) {
        let (left, rest) = notes.split_at(notes.len() / 2);
        let Some((middle, right)) = rest.split_first() else {
            return;
        };
        if middle.subtree_end <= range.start || notes[0].start >= range.end {
            return;
        }
        self.render_subtree(left, piano, range, output);
        if middle.start < range.end && middle.end > range.start {
            let mut first = range.start.max(middle.start);
            let end = range.end.min(middle.end);
            let gains = &self.gains[middle.channel];
            let mut next = gains.partition_point(|&(frame, _)| frame <= first);
            let mut gain = next.checked_sub(1).map_or(1.0, |ix| gains[ix].1);
            loop {
                let last = gains.get(next).map_or(end, |&(frame, _)| frame.min(end));
                piano.render_voice_add(
                    &middle.voice,
                    first,
                    &mut output[(first - range.start) as usize..(last - range.start) as usize],
                    gain,
                    Some(self.clip_end),
                );
                if last == end {
                    break;
                }
                first = last;
                gain = gains[next].1;
                next += 1;
            }
        }
        self.render_subtree(right, piano, range, output);
    }
}

// Onset order supplies one interval bound; a maximum end on each implicit median
// subtree supplies the other. A newly opened page needn't replay any MIDI events.
fn index(notes: &mut [Note]) -> u64 {
    let (left, rest) = notes.split_at_mut(notes.len() / 2);
    let Some((middle, right)) = rest.split_first_mut() else {
        return 0;
    };
    middle.subtree_end = middle.end.max(index(left)).max(index(right));
    middle.subtree_end
}
