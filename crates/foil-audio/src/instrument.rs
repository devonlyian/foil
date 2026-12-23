use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    ops::Range,
};

use foil_project::session::midi::effective_velocity;

use crate::{
    ClipPlan, ClipSource, MidiMessage, frame_at, plugin::InstrumentEvent,
    streaming::MAX_INSTRUMENT_PAGE_EVENTS,
};

pub(crate) const MAX_INSTRUMENT_EVENTS: usize = 4096;
pub(crate) const INSTRUMENT_OVERFLOW: &str =
    "Instrument MIDI overflow. Reduce note density and retry.";
const PEDAL: u8 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EventLayer {
    Score,
    Live,
    Overdub(u64),
    /// Release all passes at a monitoring boundary without tracking pass IDs on the callback.
    AllOverdubs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventKind {
    Message(MidiMessage),
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SourceEvent {
    pub(crate) offset: u32,
    pub(crate) source: EventLayer,
    pub(crate) event: EventKind,
}

impl SourceEvent {
    fn score(offset: u32, event: EventKind) -> Self {
        Self {
            offset,
            source: EventLayer::Score,
            event,
        }
    }
}

const fn message(status: u8, data1: u8, data2: u8) -> MidiMessage {
    MidiMessage {
        status,
        data1,
        data2,
    }
}

fn note_off(on: MidiMessage) -> MidiMessage {
    message(0x80 | (on.status & 15), on.data1, 0)
}

#[derive(Clone, Copy)]
struct ScoreEvent {
    frame: u64,
    kind: EventKind,
    note_off: Option<usize>,
}

#[derive(Clone, Copy)]
struct ScoreNote {
    range_start: u64,
    range_end: u64,
    released_at: u64,
    subtree_end: u64,
    on: MidiMessage,
}

#[derive(Clone, Copy)]
struct Control {
    frame: u64,
    order: usize,
    message: MidiMessage,
}

pub(crate) struct InstrumentScore {
    events: Vec<ScoreEvent>,
    notes: Vec<ScoreNote>,
    controls: Vec<Vec<Control>>,
}

impl InstrumentScore {
    pub(crate) fn prepare(
        clips: &[ClipPlan],
        rate_hz: u32,
        wanted: &impl Fn() -> bool,
    ) -> Option<Self> {
        let mut events = Vec::new();
        let mut notes = Vec::new();
        let mut controls: HashMap<(u8, u8), Vec<Control>> = HashMap::new();
        let mut ordered = Vec::new();
        let mut note_indices = Vec::new();
        let mut channels: [ChaseChannel; 16] = std::array::from_fn(|_| ChaseChannel::default());
        for clip in clips {
            if !wanted() {
                return None;
            }
            let ClipSource::Midi(score) = &clip.source else {
                unreachable!("an instrument slot can contain only MIDI clips");
            };
            let clip_end = frame_at(clip.range_ticks.end, rate_hz);
            let phrase = &score.phrase;
            note_indices.resize(phrase.notes().len(), 0);
            let frame = |pulse| score.frame_at_pulse(pulse, rate_hz).min(clip_end);
            for (ix, note) in phrase.notes().iter().enumerate() {
                if ix & 1023 == 0 && !wanted() {
                    return None;
                }
                let end_pulse = note.start_pulse + note.duration_pulses;
                let start = frame(note.start_pulse);
                let end = frame(end_pulse);
                if start == end {
                    continue;
                }
                let on = message(
                    0x90 | note.channel,
                    note.pitch,
                    effective_velocity(note.velocity, score.velocity_percent),
                );
                ordered.push(((note.start_pulse, 2, ix), start, on));
                ordered.push(((end_pulse, 0, ix), end, note_off(on)));
            }
            for (ix, point) in phrase.cc().iter().enumerate() {
                if ix & 1023 == 0 && !wanted() {
                    return None;
                }
                ordered.push((
                    (point.pulse, 1, ix),
                    frame(point.pulse),
                    message(0xb0 | point.channel, point.controller, point.value),
                ));
            }
            // Ordering by pulse (not frame) preserves causal order after rounding.
            ordered.sort_unstable_by_key(|event| event.0);
            for (ix, ((_, _, original_index), frame, message)) in ordered.drain(..).enumerate() {
                if ix & 1023 == 0 && !wanted() {
                    return None;
                }
                let channel = message.status & 15;
                let state = &mut channels[usize::from(channel)];
                let mut note_off = None;
                match message.status & 0xf0 {
                    0x90 => {
                        note_indices[original_index] = notes.len();
                        state.on(frame, clip_end, message, &mut notes);
                    }
                    0x80 => {
                        let ix = note_indices[original_index];
                        if !state.off(frame, ix, &mut notes) {
                            // A previous channel mode message already released it.
                            continue;
                        }
                        note_off = Some(ix);
                    }
                    0xb0 => {
                        if let Some(message) = state.control(frame, message, &mut notes) {
                            controls
                                .entry((channel, message.data1))
                                .or_default()
                                .push(Control {
                                    frame,
                                    order: events.len(),
                                    message,
                                });
                        }
                    }
                    _ => unreachable!("validated score message"),
                }
                events.push(ScoreEvent {
                    frame,
                    kind: EventKind::Message(message),
                    note_off,
                });
            }
            for (channel, state) in channels.iter_mut().enumerate() {
                state.held.clear();
                state.sustained.clear();
                if std::mem::take(&mut state.sustain) {
                    let channel = channel as u8;
                    controls.entry((channel, PEDAL)).or_default().push(Control {
                        frame: clip_end,
                        order: events.len(),
                        message: message(0xb0 | channel, PEDAL, 0),
                    });
                }
            }
            // Adjacent clips can share a frame; this release precedes the next clip.
            events.push(ScoreEvent {
                frame: clip_end,
                kind: EventKind::Release,
                note_off: None,
            });
        }
        if !wanted() {
            return None;
        }
        index_notes(&mut notes);
        Some(Self {
            events,
            notes,
            controls: controls.into_values().collect(),
        })
    }

    pub(crate) fn append(
        &self,
        range: Range<u64>,
        offset: u32,
        out: &mut Vec<SourceEvent>,
        limit: usize,
    ) -> bool {
        let events = self.events_in(&range);
        if out.len() > limit || events.len() > limit - out.len() {
            return false;
        }
        out.extend(events.iter().map(|event| {
            SourceEvent::score(offset + (event.frame - range.start) as u32, event.kind)
        }));
        true
    }

    pub(crate) fn append_chased(
        &self,
        range: Range<u64>,
        offset: u32,
        out: &mut Vec<SourceEvent>,
        limit: usize,
    ) -> bool {
        let first_len = out.len();
        for event in self.events_in(&range) {
            if event.frame == range.start
                && event.note_off.is_some_and(|ix| {
                    let note = self.notes[ix];
                    note.range_start < range.start && note.range_end == range.start
                })
            {
                // Chase omitted the ending voice; its Off must not lift an overlapping key.
                continue;
            }
            if out.len() >= limit {
                out.truncate(first_len);
                return false;
            }
            out.push(SourceEvent::score(
                offset + (event.frame - range.start) as u32,
                event.kind,
            ));
        }
        first_len <= limit
    }

    fn events_in(&self, range: &Range<u64>) -> &[ScoreEvent] {
        let first = self
            .events
            .partition_point(|event| event.frame < range.start);
        let end = self.events[first..].partition_point(|event| event.frame < range.end);
        &self.events[first..][..end]
    }

    pub(crate) fn chase(&self, frame: u64) -> Vec<SourceEvent> {
        let mut controls = Vec::new();
        for history in &self.controls {
            let i = history.partition_point(|control| control.frame < frame);
            if i > 0 {
                controls.push(history[i - 1]);
            }
        }
        controls.sort_unstable_by_key(|control| (control.order, control.message));
        let mut out: Vec<_> = controls
            .into_iter()
            .map(|control| SourceEvent::score(0, EventKind::Message(control.message)))
            .collect();
        // Recreate voices whose keys are up before re-pressing held keys. Otherwise a
        // held key of the same pitch would mask the sustain-only attack.
        for sustained in [true, false] {
            if !chase_notes(&self.notes, frame, sustained, &mut out) {
                break;
            }
        }
        out
    }
}

#[derive(Default)]
struct ChaseChannel {
    sustain: bool,
    held: HashSet<usize>,
    sustained: Vec<usize>,
}

impl ChaseChannel {
    fn on(&mut self, frame: u64, clip_end: u64, midi: MidiMessage, notes: &mut Vec<ScoreNote>) {
        self.held.insert(notes.len());
        notes.push(ScoreNote {
            range_start: frame,
            range_end: clip_end,
            released_at: u64::MAX,
            subtree_end: 0,
            on: midi,
        });
    }

    fn off(&mut self, frame: u64, ix: usize, notes: &mut [ScoreNote]) -> bool {
        if !self.held.remove(&ix) {
            return false;
        }
        let note = &mut notes[ix];
        note.released_at = frame;
        if self.sustain {
            self.sustained.push(ix);
        } else {
            note.range_end = frame;
        }
        true
    }

    /// Returns the controller state to remember, if this event changes it.
    fn control(
        &mut self,
        frame: u64,
        midi: MidiMessage,
        notes: &mut [ScoreNote],
    ) -> Option<MidiMessage> {
        match midi.data1 {
            PEDAL => {
                self.sustain = midi.data2 >= 64;
                if !self.sustain {
                    self.end_sustained(notes, frame);
                }
                Some(midi)
            }
            120 | 123 => {
                for ix in self.held.drain() {
                    notes[ix].range_end = frame;
                }
                self.end_sustained(notes, frame);
                std::mem::take(&mut self.sustain).then(|| message(midi.status, PEDAL, 0))
            }
            _ => Some(midi),
        }
    }

    fn end_sustained(&mut self, notes: &mut [ScoreNote], frame: u64) {
        for ix in self.sustained.drain(..) {
            notes[ix].range_end = frame;
        }
    }
}

fn index_notes(notes: &mut [ScoreNote]) -> u64 {
    let (left, rest) = notes.split_at_mut(notes.len() / 2);
    let Some((middle, right)) = rest.split_first_mut() else {
        return 0;
    };
    middle.subtree_end = middle
        .range_end
        .max(index_notes(left))
        .max(index_notes(right));
    middle.subtree_end
}

fn chase_notes(
    notes: &[ScoreNote],
    frame: u64,
    sustained: bool,
    out: &mut Vec<SourceEvent>,
) -> bool {
    let (left, rest) = notes.split_at(notes.len() / 2);
    let Some((middle, right)) = rest.split_first() else {
        return true;
    };
    if middle.subtree_end <= frame || notes[0].range_start >= frame {
        return true;
    }
    if !chase_notes(left, frame, sustained, out) {
        return false;
    }
    if middle.range_start < frame
        && frame < middle.range_end
        && (middle.released_at < frame) == sustained
    {
        out.push(SourceEvent::score(0, EventKind::Message(middle.on)));
        if sustained && out.len() <= MAX_INSTRUMENT_PAGE_EVENTS {
            out.push(SourceEvent::score(
                0,
                EventKind::Message(note_off(middle.on)),
            ));
        }
        if out.len() > MAX_INSTRUMENT_PAGE_EVENTS {
            return false;
        }
    }
    chase_notes(right, frame, sustained, out)
}

const PEDAL_KEY: u8 = 128;

struct InstrumentChannel {
    // A count is a FIFO of indistinguishable presses of the same key by one layer.
    owners: HashMap<(EventLayer, u8), u16>,
    keys: [u16; 128],
    pedals: usize,
}

impl Default for InstrumentChannel {
    fn default() -> Self {
        Self {
            owners: HashMap::new(),
            keys: [0; 128],
            pedals: 0,
        }
    }
}

impl InstrumentChannel {
    fn off(&mut self, layer: EventLayer, pitch: u8) -> Option<bool> {
        let Entry::Occupied(mut entry) = self.owners.entry((layer, pitch)) else {
            return None;
        };
        *entry.get_mut() -= 1;
        if *entry.get() == 0 {
            entry.remove();
        }
        let keys = &mut self.keys[usize::from(pitch)];
        *keys -= 1;
        Some(*keys == 0)
    }

    fn release(&mut self, layer: EventLayer) -> (u128, usize, bool) {
        if self.owners.is_empty() {
            return (0, 0, false);
        }
        let mut off = 0;
        let mut released = 0;
        let had_pedal = self.pedals != 0;
        self.owners.retain(|&(owner, pitch), &mut count| {
            if owner != layer
                && !(layer == EventLayer::AllOverdubs && matches!(owner, EventLayer::Overdub(_)))
            {
                return true;
            }
            if pitch == PEDAL_KEY {
                self.pedals -= 1;
                return false;
            }
            let keys = &mut self.keys[usize::from(pitch)];
            *keys -= count;
            if *keys == 0 {
                off |= 1 << pitch;
            }
            released += usize::from(count);
            false
        });
        (off, released, had_pedal && self.pedals == 0)
    }

    /// Changes the layer pedal, returning whether the effective channel pedal changed.
    fn pedal(&mut self, layer: EventLayer, down: bool) -> bool {
        if down {
            if let Entry::Vacant(entry) = self.owners.entry((layer, PEDAL_KEY)) {
                entry.insert(1);
                self.pedals += 1;
                return self.pedals == 1;
            }
        } else if self.owners.remove(&(layer, PEDAL_KEY)).is_some() {
            self.pedals -= 1;
            return self.pedals == 0;
        }
        false
    }
}

pub(crate) struct InstrumentEvents {
    channels: [InstrumentChannel; 16],
    pressed: usize,
    output: Vec<InstrumentEvent>,
}

impl InstrumentEvents {
    pub(crate) fn new() -> Self {
        Self {
            channels: std::array::from_fn(|_| InstrumentChannel::default()),
            pressed: 0,
            output: Vec::with_capacity(MAX_INSTRUMENT_EVENTS),
        }
    }

    pub(crate) fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.owners.clear();
            channel.keys.fill(0);
            channel.pedals = 0;
        }
        self.pressed = 0;
        self.output.clear();
    }

    pub(crate) fn translate(
        &mut self,
        input: &[SourceEvent],
    ) -> Result<&[InstrumentEvent], &'static str> {
        self.output.clear();
        for &event in input {
            if let Err(error) = self.apply(event) {
                self.output.clear();
                return Err(error);
            }
        }
        Ok(&self.output)
    }

    fn apply(
        &mut self,
        SourceEvent {
            offset,
            source,
            event,
        }: SourceEvent,
    ) -> Result<(), &'static str> {
        let EventKind::Message(midi) = event else {
            for channel in 0..16 {
                self.release(offset, source, channel)?;
            }
            return Ok(());
        };
        let channel = midi.status & 15;
        let state = &mut self.channels[usize::from(channel)];
        match midi.status & 0xf0 {
            0x90 if midi.data2 > 0 => {
                if self.pressed == MAX_INSTRUMENT_EVENTS {
                    return Err(INSTRUMENT_OVERFLOW);
                }
                self.pressed += 1;
                *state.owners.entry((source, midi.data1)).or_default() += 1;
                let keys = &mut state.keys[usize::from(midi.data1)];
                *keys += 1;
                if *keys == 1 {
                    self.emit(offset, midi)?;
                }
            }
            0x80 | 0x90 => {
                if let Some(last) = state.off(source, midi.data1) {
                    self.pressed -= 1;
                    if last {
                        self.emit(offset, midi)?;
                    }
                }
            }
            0xb0 => match midi.data1 {
                PEDAL => {
                    if state.pedal(source, midi.data2 >= 64) {
                        self.emit(offset, midi)?;
                    }
                }
                120 | 123 => {
                    self.release(offset, source, channel)?;
                    if self.channels[usize::from(channel)].owners.is_empty() {
                        self.emit(offset, midi)?;
                    }
                }
                _ => self.emit(offset, midi)?,
            },
            _ => unreachable!("validated instrument MIDI event"),
        }
        Ok(())
    }

    fn release(
        &mut self,
        offset: u32,
        source: EventLayer,
        channel: u8,
    ) -> Result<(), &'static str> {
        let (mut off, released, pedal_up) = self.channels[usize::from(channel)].release(source);
        self.pressed -= released;
        while off != 0 {
            let pitch = off.trailing_zeros() as u8;
            self.emit(offset, message(0x80 | channel, pitch, 0))?;
            off &= off - 1;
        }
        if pedal_up {
            self.emit(offset, message(0xb0 | channel, PEDAL, 0))?;
        }
        Ok(())
    }

    fn emit(&mut self, offset: u32, midi: MidiMessage) -> Result<(), &'static str> {
        if self.output.len() == MAX_INSTRUMENT_EVENTS {
            return Err(INSTRUMENT_OVERFLOW);
        }
        self.output.push(InstrumentEvent::new(offset, midi));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
