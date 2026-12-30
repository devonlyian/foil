use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{BufRead, BufReader, BufWriter, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use foil_project::{
    session::{
        ChannelId,
        midi::{CcInput, MidiRecordMode, MidiRecordedPass, NoteInput},
    },
    time::{TempoMap, Time, TimeError},
};
use rtrb::{Consumer, Producer};
use serde::{Deserialize, Deserializer, Serialize};

use crate::midi::{MidiInputRoute, MidiMessage, MidiPlaybackEvent, MidiTapEvent};

use super::{
    BeatGrid, CommitBlock, FrameSchedule, RecordingLayout, RecordingStorageError,
    journal::open_regular,
};

const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_LINE: u64 = 128;
const CHECKPOINT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RecordedMidiPass {
    /// Zero-based gate ordinal, including earlier empty passes.
    pub index: u64,
    pub track: ChannelId,
    pub mode: MidiRecordMode,
    pub pass: MidiRecordedPass,
}

impl RecordedMidiPass {
    pub fn new(index: u64, track: ChannelId, mode: MidiRecordMode, pass: MidiRecordedPass) -> Self {
        Self {
            index,
            track,
            mode,
            pass,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "MidiWire", into = "MidiWire")]
pub(super) struct MidiSchedule {
    track: u64,
    mode: MidiRecordMode,
    clock: MidiClock,
    start_frame: u64,
    count_in_frames: u64,
    loop_range: Option<Range<u64>>,
    punch: Option<Range<u64>>,
}

/// What the registry entry says about the tempo map in the base project.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MidiClock {
    /// Version 2 entries: one integer tempo in 4/4.
    Bpm(u16),
    Map {
        count_in_bars: u8,
        tempo_digest: [u8; 32],
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MidiWire {
    track: u64,
    mode: MidiRecordMode,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    tempo_bpm: Option<u16>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    count_in_bars: Option<u8>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    tempo_digest: Option<[u8; 32]>,
    start_frame: u64,
    count_in_frames: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    loop_range: Option<Range<u64>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    punch: Option<Range<u64>>,
}

/// An optional field that may be left out but never written as null.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl TryFrom<MidiWire> for MidiSchedule {
    type Error = &'static str;

    fn try_from(wire: MidiWire) -> Result<Self, Self::Error> {
        let clock = match (wire.tempo_bpm, wire.count_in_bars, wire.tempo_digest) {
            (Some(bpm), None, None) => MidiClock::Bpm(bpm),
            (None, Some(count_in_bars), Some(tempo_digest)) => MidiClock::Map {
                count_in_bars,
                tempo_digest,
            },
            _ => return Err("Invalid MIDI recording tempo"),
        };
        Ok(Self {
            track: wire.track,
            mode: wire.mode,
            clock,
            start_frame: wire.start_frame,
            count_in_frames: wire.count_in_frames,
            loop_range: wire.loop_range,
            punch: wire.punch,
        })
    }
}

impl From<MidiSchedule> for MidiWire {
    fn from(midi: MidiSchedule) -> Self {
        let (tempo_bpm, count_in_bars, tempo_digest) = match midi.clock {
            MidiClock::Bpm(bpm) => (Some(bpm), None, None),
            MidiClock::Map {
                count_in_bars,
                tempo_digest,
            } => (None, Some(count_in_bars), Some(tempo_digest)),
        };
        Self {
            track: midi.track,
            mode: midi.mode,
            tempo_bpm,
            count_in_bars,
            tempo_digest,
            start_frame: midi.start_frame,
            count_in_frames: midi.count_in_frames,
            loop_range: midi.loop_range,
            punch: midi.punch,
        }
    }
}

impl MidiSchedule {
    pub(super) fn new(route: &MidiInputRoute, schedule: &FrameSchedule) -> Self {
        let ChannelId::Track(track) = route.track else {
            unreachable!("a validated MIDI route targets a project instrument");
        };
        Self {
            track,
            mode: route.mode,
            clock: MidiClock::Map {
                count_in_bars: schedule.count_in_bars(),
                tempo_digest: schedule.grid.tempo.digest(),
            },
            start_frame: schedule.start_frame(),
            count_in_frames: schedule.count_in_frames(),
            loop_range: schedule.loop_range(),
            punch: schedule.punch(),
        }
    }

    pub(super) fn track(&self) -> ChannelId {
        ChannelId::Track(self.track)
    }

    /// Whether the entry predates tempo maps.
    pub(super) fn is_legacy(&self) -> bool {
        matches!(self.clock, MidiClock::Bpm(_))
    }

    /// Whether this schedule was compiled from `tempo`.
    pub(super) fn matches_tempo(&self, tempo: &TempoMap, rate_hz: u32) -> bool {
        let grid = BeatGrid::new(rate_hz, tempo);
        let count_in = |bars| grid.count_in_frames(self.start_frame, bars) == self.count_in_frames;
        match self.clock {
            MidiClock::Map {
                count_in_bars,
                tempo_digest,
            } => tempo_digest == tempo.digest() && count_in(count_in_bars),
            MidiClock::Bpm(bpm) => {
                tempo.is_constant()
                    && tempo.initial_rate().bpm() == f64::from(bpm)
                    && matches!(
                        tempo.meters(),
                        [meter] if (meter.numerator(), meter.denominator()) == (4, 4)
                    )
                    && (0..=2).any(count_in)
            }
        }
    }

    pub(super) fn validate(&self, layout: &RecordingLayout) -> Result<(), &'static str> {
        let bounds = self.punch.as_ref().or(self.loop_range.as_ref());
        let valid_time = |frame| Time::from_frames(frame, layout.rate_hz).is_ok();
        let valid_clock = match self.clock {
            MidiClock::Bpm(bpm) => bpm != 0,
            MidiClock::Map { count_in_bars, .. } => count_in_bars <= 2,
        };
        if !valid_clock
            || !valid_time(self.start_frame)
            || layout.looping != self.loop_range.is_some()
            || self.loop_range.as_ref().is_some_and(|range| {
                range.start != self.start_frame || range.is_empty() || !valid_time(range.end)
            })
            || self.punch.as_ref().is_some_and(|range| {
                range.is_empty()
                    || !valid_time(range.end)
                    || range.start < self.start_frame
                    || self
                        .loop_range
                        .as_ref()
                        .is_some_and(|cycle| range.end > cycle.end)
            })
            || bounds.map(|range| range.end - range.start) != layout.pass_frames
            || bounds.map_or(self.start_frame, |range| range.start) != layout.first_start_frame
        {
            return Err("Invalid MIDI recording schedule");
        }
        Ok(())
    }

    fn period(&self) -> Option<u64> {
        self.loop_range
            .as_ref()
            .map(|range| range.end - range.start)
    }

    fn gate_start(&self, pass: u64) -> u64 {
        let lead = self
            .punch
            .as_ref()
            .map_or(0, |range| range.start - self.start_frame);
        self.count_in_frames + lead + pass * self.period().unwrap_or(0)
    }

    fn gate_position(&self, frame: u64) -> Option<(u64, u64)> {
        let frame = frame.checked_sub(self.count_in_frames)?;
        let (pass, offset) = self.period().map_or((0, frame), |n| (frame / n, frame % n));
        let start = self
            .punch
            .as_ref()
            .map_or(0, |range| range.start - self.start_frame);
        let relative = offset.checked_sub(start)?;
        if self
            .punch
            .as_ref()
            .is_some_and(|range| relative >= range.end - range.start)
        {
            return None;
        }
        Some((pass, relative))
    }
}

pub(super) fn events_path(directory: &Path) -> PathBuf {
    directory.join("events.jsonl")
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Row {
    Event(EventRow),
    Through(ThroughRow),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventRow {
    pass: u64,
    frame: u64,
    status: u8,
    data1: u8,
    data2: u8,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThroughRow {
    pass: u64,
    through: u64,
}

#[derive(Clone, Copy)]
struct Event {
    frame: u64,
    message: MidiMessage,
}

#[derive(Default)]
struct Keys<T> {
    pressed: BTreeMap<(u8, u8), VecDeque<T>>,
}

impl<T> Keys<T> {
    fn on(&mut self, channel: u8, pitch: u8, note: T) {
        self.pressed
            .entry((channel, pitch))
            .or_default()
            .push_back(note);
    }

    fn off(&mut self, channel: u8, pitch: u8) -> Option<T> {
        let key = (channel, pitch);
        let notes = self.pressed.get_mut(&key)?;
        let note = notes.pop_front();
        if notes.is_empty() {
            self.pressed.remove(&key);
        }
        note
    }
}

pub(super) struct MidiWriter {
    path: PathBuf,
    sink: BufWriter<File>,
    schedule: MidiSchedule,
    progress: Option<ThroughRow>,
    checkpoint: Option<ThroughRow>,
    last_flush: Option<Instant>,
    held: Keys<u8>,
    controls: BTreeMap<(u8, u8), u8>,
    input_in_pass: bool,
    overdub: Vec<MidiPlaybackEvent>,
    bytes: u64,
    amended: bool,
}

impl MidiWriter {
    pub(super) fn new(
        directory: &Path,
        schedule: MidiSchedule,
    ) -> Result<Self, RecordingStorageError> {
        let path = events_path(directory);
        let file = File::create_new(&path).map_err(|err| RecordingStorageError::io(&path, err))?;
        Ok(Self {
            path,
            sink: BufWriter::new(file),
            schedule,
            progress: None,
            checkpoint: None,
            last_flush: None,
            held: Keys::default(),
            controls: BTreeMap::new(),
            input_in_pass: false,
            overdub: Vec::new(),
            bytes: 0,
            amended: false,
        })
    }

    fn append(&mut self, row: Row) -> Result<(), RecordingStorageError> {
        // Every row has a fixed shape and integer fields. Serialize into a fixed-size buffer.
        let mut line = [0; MAX_LINE as usize];
        let mut tail = &mut line[..];
        serde_json::to_writer(&mut tail, &row).map_err(|source| RecordingStorageError::Json {
            path: self.path.clone(),
            source,
        })?;
        let len = MAX_LINE as usize - tail.len();
        line[len] = b'\n';
        self.bytes += (len + 1) as u64;
        if self.bytes > MAX_BYTES {
            return Err(RecordingStorageError::invalid(
                &self.path,
                "the MIDI recording exceeds 64 MiB",
            ));
        }
        self.sink
            .write_all(&line[..=len])
            .map_err(|err| RecordingStorageError::io(&self.path, err))
    }

    pub(super) fn flush(&mut self, sync: bool) -> Result<(), RecordingStorageError> {
        if let Some(progress) = self.progress
            && (Some(progress) != self.checkpoint || self.amended)
        {
            self.append(Row::Through(progress))?;
            self.checkpoint = Some(progress);
            self.amended = false;
        }
        self.sink
            .flush()
            .and_then(|()| {
                if sync {
                    self.sink.get_ref().sync_all()
                } else {
                    Ok(())
                }
            })
            .map_err(|err| RecordingStorageError::io(&self.path, err))
    }

    fn event(
        &mut self,
        pass: u64,
        frame: u64,
        message: MidiMessage,
    ) -> Result<(), RecordingStorageError> {
        let MidiMessage {
            status,
            data1,
            data2,
        } = message;
        self.append(Row::Event(EventRow {
            pass,
            frame,
            status,
            data1,
            data2,
        }))?;
        if let Some(period_frames) = self
            .schedule
            .period()
            .filter(|_| self.schedule.mode == MidiRecordMode::Merge)
        {
            self.overdub.push(MidiPlaybackEvent {
                frame: self.schedule.gate_start(pass) + frame + period_frames,
                message,
                period_frames,
                layer: pass,
            });
        }
        Ok(())
    }

    fn seed(&mut self, pass: u64) -> Result<(), RecordingStorageError> {
        let controls = std::mem::take(&mut self.controls);
        for (&(channel, controller), &value) in &controls {
            self.event(pass, 0, message(0xb0 | channel, controller, value))?;
        }
        self.controls = controls;
        self.input_in_pass = true;
        Ok(())
    }

    fn open(&mut self, pass: u64) -> Result<(), RecordingStorageError> {
        if self.amended {
            self.flush(false)?;
        }
        self.input_in_pass = false;
        if !self.held.pressed.is_empty() {
            self.seed(pass)?;
            let held = std::mem::take(&mut self.held);
            for (&(channel, pitch), velocities) in &held.pressed {
                for &velocity in velocities {
                    self.event(pass, 0, message(0x90 | channel, pitch, velocity))?;
                }
            }
            self.held = held;
        }
        Ok(())
    }

    fn accept(
        &mut self,
        event: MidiTapEvent,
        coordinate: Option<(u64, u64)>,
    ) -> Result<(), RecordingStorageError> {
        let message = event.message;
        let channel = message.status & 15;
        let kind = message.status & 0xf0;
        if kind == 0x90 && message.data2 != 0 {
            self.held.on(channel, message.data1, message.data2);
        } else if matches!(kind, 0x80 | 0x90) && self.held.off(channel, message.data1).is_none() {
            return Ok(());
        }
        if let Some((pass, frame)) = coordinate {
            if !self.input_in_pass {
                self.seed(pass)?;
            }
            self.event(pass, frame, message)?;
            self.amended = true;
        }
        if kind == 0xb0 {
            match message.data1 {
                120 | 123 => self.held.pressed.retain(|(ch, _), _| *ch != channel),
                121 => self.controls.retain(|(ch, _), _| *ch != channel),
                0..120 => {
                    self.controls
                        .insert((channel, message.data1), message.data2);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn reset(&mut self, gate: Option<(u64, u64)>) -> Result<(), RecordingStorageError> {
        let keys = std::mem::take(&mut self.held);
        let controls = std::mem::take(&mut self.controls);
        if let Some((pass, frame)) = gate {
            for ((ch, pitch), notes) in keys.pressed {
                for _ in notes {
                    self.event(pass, frame, message(0x80 | ch, pitch, 0))?;
                }
            }
            for ((ch, cc), value) in controls {
                if cc == 64 && value >= 64 {
                    self.event(pass, frame, message(0xb0 | ch, cc, 0))?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn commit(
        &mut self,
        block: CommitBlock,
        tap: &mut Consumer<MidiTapEvent>,
        playback: &mut Producer<MidiPlaybackEvent>,
        now: Instant,
    ) -> Result<u64, RecordingStorageError> {
        let gate = block
            .writing
            .then(|| self.schedule.gate_position(block.stream_frame))
            .flatten();
        let mut opened = gate.is_none_or(|(pass, _)| self.progress.is_some_and(|p| p.pass == pass));
        if block.midi_reset {
            self.reset(gate.filter(|_| opened))?;
        }
        for _ in 0..block.midi_events {
            let event = tap.pop().map_err(|_| {
                RecordingStorageError::invalid(&self.path, "missing committed MIDI input")
            })?;
            let origin = self.schedule.gate_position(event.frame);
            let prior = origin.filter(|&(pass, frame)| {
                self.progress
                    .is_some_and(|p| p.pass == pass && frame < p.through)
            });
            if let Some((pass, _)) = gate {
                if !opened && event.frame < block.stream_frame {
                    self.accept(event, prior)?;
                    continue;
                }
                if !opened {
                    self.open(pass)?;
                    opened = true;
                }
                // A late input stamped before this gate was already held at its start.
                let frame = origin
                    .filter(|(index, _)| *index == pass)
                    .map_or(0, |(_, frame)| frame);
                self.accept(event, Some((pass, frame)))?;
            } else {
                self.accept(event, prior)?;
            }
        }
        let mut close_at = None;
        if let Some((pass, relative)) = gate {
            if !opened {
                self.open(pass)?;
            }
            let through = relative + block.frames as u64;
            self.progress = Some(ThroughRow { pass, through });
            let limit = self
                .schedule
                .punch
                .as_ref()
                .map(|r| r.end - r.start)
                .or(self.schedule.period());
            if limit == Some(through) {
                self.flush(true)?;
                self.last_flush = Some(now);
                if self.input_in_pass {
                    close_at = Some((pass, block.stream_frame + block.frames as u64 - 1));
                }
            }
        }
        let last = *self.last_flush.get_or_insert(now);
        if now.duration_since(last) >= CHECKPOINT {
            self.flush(false)?;
            self.last_flush = Some(now);
        }
        // Send events a rotation ahead as soon as their block commits. Waiting
        // until the pass ends would race the next rotation at the start of the gate.
        if let Some(period) = self
            .schedule
            .period()
            .filter(|_| self.schedule.mode == MidiRecordMode::Merge)
        {
            return Ok(self.playback(playback, period, close_at));
        }
        Ok(0)
    }

    fn playback(
        &mut self,
        queue: &mut Producer<MidiPlaybackEvent>,
        period_frames: u64,
        close_at: Option<(u64, u64)>,
    ) -> u64 {
        let mut dropped = 0;
        let mut push = |event| {
            dropped += u64::from(queue.push(event).is_err());
        };
        for event in self.overdub.drain(..) {
            push(event);
        }
        if let Some((layer, end)) = close_at {
            let mut send = |message| {
                push(MidiPlaybackEvent {
                    frame: end + period_frames,
                    message,
                    period_frames,
                    layer,
                })
            };
            for (&(ch, pitch), notes) in &self.held.pressed {
                for _ in notes {
                    send(message(0x80 | ch, pitch, 0));
                }
            }
            for (&(ch, cc), &value) in &self.controls {
                if cc == 64 && value >= 64 {
                    send(message(0xb0 | ch, cc, 0));
                }
            }
        }
        dropped
    }
}

fn message(status: u8, data1: u8, data2: u8) -> MidiMessage {
    MidiMessage {
        status,
        data1,
        data2,
    }
}

#[derive(Default)]
struct Trace {
    events: Vec<Event>,
    confirmed: usize,
    through: u64,
}

pub(super) fn read_passes(
    directory: &Path,
    layout: &RecordingLayout,
    tempo: &TempoMap,
    wav_frames: Option<u64>,
) -> Result<MidiSummary, RecordingStorageError> {
    let Some(midi) = &layout.midi else {
        return Ok(MidiSummary {
            common_frames: wav_frames.unwrap_or(0),
            midi_frames: None,
            passes: Vec::new(),
        });
    };
    let path = events_path(directory);
    let file = open_regular(&path, false)?;
    let invalid = || {
        RecordingStorageError::invalid(
            &path,
            "invalid MIDI event or progress marker; original retained",
        )
    };
    if file
        .metadata()
        .map_err(|err| RecordingStorageError::io(&path, err))?
        .len()
        > MAX_BYTES
    {
        return Err(invalid());
    }
    let mut reader = BufReader::new(file);
    let mut line = Vec::with_capacity(MAX_LINE as usize);
    let mut traces = Vec::<Trace>::new();
    let mut last = None::<ThroughRow>;
    loop {
        line.clear();
        reader
            .by_ref()
            .take(MAX_LINE)
            .read_until(b'\n', &mut line)
            .map_err(|err| RecordingStorageError::io(&path, err))?;
        if line.is_empty() {
            break;
        }
        if line.last() != Some(&b'\n') {
            if line.len() == MAX_LINE as usize {
                loop {
                    let trailing = reader
                        .fill_buf()
                        .map_err(|err| RecordingStorageError::io(&path, err))?;
                    if trailing.is_empty() {
                        break;
                    }
                    if trailing.contains(&b'\n') {
                        return Err(invalid());
                    }
                    let len = trailing.len();
                    reader.consume(len);
                }
            }
            break;
        }
        let row: Row = serde_json::from_slice(&line).map_err(|_| invalid())?;
        let pass = match &row {
            Row::Event(event) => event.pass,
            Row::Through(progress) => progress.pass,
        };
        let expected = last.map_or(0, |row| row.pass);
        if pass != expected
            && !(layout.looping
                && pass == expected + 1
                && last.is_some_and(|row| Some(row.through) == layout.pass_frames))
        {
            return Err(invalid());
        }
        let ix = usize::try_from(pass).map_err(|_| invalid())?;
        if ix == traces.len() {
            traces.push(Trace::default());
        }
        let trace = traces.get_mut(ix).ok_or_else(invalid)?;
        match row {
            Row::Event(row) => {
                let message = MidiMessage::from_bytes(&[row.status, row.data1, row.data2])
                    .ok_or_else(invalid)?;
                if layout.pass_frames.is_some_and(|limit| row.frame >= limit) {
                    return Err(invalid());
                }
                trace.events.push(Event {
                    frame: row.frame,
                    message,
                });
            }
            Row::Through(row) => {
                if row.through == 0
                    || row.through < trace.through
                    || layout.pass_frames.is_some_and(|limit| row.through > limit)
                    || trace.events[trace.confirmed..]
                        .iter()
                        .any(|event| event.frame >= row.through)
                    || layout
                        .first_start_frame
                        .checked_add(row.through)
                        .is_none_or(|end| Time::from_frames(end, layout.rate_hz).is_err())
                {
                    return Err(invalid());
                }
                trace.through = row.through;
                trace.confirmed = trace.events.len();
                last = Some(row);
            }
        }
    }
    let recorded = last
        .map_or(Some(0), |row| {
            row.pass
                .checked_mul(layout.pass_frames.unwrap_or(0))?
                .checked_add(row.through)
        })
        .ok_or_else(invalid)?;
    if recorded > layout.max_file_frames() {
        return Err(invalid());
    }
    let common = wav_frames.map_or(recorded, |wav| wav.min(recorded));
    let mut remaining = common;
    let mut passes = Vec::new();
    let mut last_complete = None;
    for (index, mut trace) in traces.into_iter().enumerate() {
        let through = trace.through.min(remaining);
        if through == 0 {
            break;
        }
        remaining -= through;
        trace.events.truncate(trace.confirmed);
        trace.events.sort_by_key(|event| event.frame);
        let pass = assemble(
            tempo,
            layout,
            through,
            trace
                .events
                .into_iter()
                .take_while(|event| event.frame < through),
        )
        .map_err(|_| invalid())?;
        if !pass.is_empty() {
            if Some(through) == layout.pass_frames {
                last_complete = Some(passes.len());
            }
            passes.push(RecordedMidiPass::new(
                index as u64,
                midi.track(),
                midi.mode,
                pass,
            ));
        }
    }
    if midi.mode == MidiRecordMode::Takes && !passes.is_empty() {
        let selected = last_complete.unwrap_or(passes.len() - 1);
        passes = passes
            .into_iter()
            .enumerate()
            .map(|(index, result)| RecordedMidiPass {
                pass: result.pass.with_activation(index == selected),
                ..result
            })
            .collect();
    }
    Ok(MidiSummary {
        common_frames: common,
        midi_frames: Some(recorded),
        passes,
    })
}

pub(super) struct MidiSummary {
    pub(super) common_frames: u64,
    pub(super) midi_frames: Option<u64>,
    pub(super) passes: Vec<RecordedMidiPass>,
}

/// Maps one pass onto the song. Loop passes share the song range of the first.
fn assemble(
    tempo: &TempoMap,
    layout: &RecordingLayout,
    through: u64,
    events: impl Iterator<Item = Event>,
) -> Result<MidiRecordedPass, TimeError> {
    let at = |frame| {
        Time::from_frames(layout.first_start_frame + frame, layout.rate_hz)
            .and_then(|time| tempo.pulse_at(time))
    };
    let start = at(0)?;
    let length = (at(through)? - start).max(1);
    let mut notes = Vec::new();
    let mut cc = BTreeMap::new();
    let mut held = Keys::<(u64, u8)>::default();
    let mut close = |channel, pitch, (start, velocity): (u64, u8), end: u64| {
        notes.push(NoteInput::new(
            channel,
            pitch,
            start,
            (end - start).max(1),
            velocity,
        ));
    };
    for Event {
        frame,
        message: MidiMessage {
            status,
            data1,
            data2,
        },
    } in events
    {
        let ch = status & 15;
        let end = (at(frame)? - start).min(length);
        let at = end.min(length - 1);
        match status & 0xf0 {
            0x90 if data2 > 0 => held.on(ch, data1, (at, data2)),
            0x80 | 0x90 => {
                if let Some(note) = held.off(ch, data1) {
                    close(ch, data1, note, end);
                }
            }
            0xb0 => {
                if matches!(data1, 120 | 123) {
                    held.pressed.retain(|&(channel, pitch), pending| {
                        if channel != ch {
                            return true;
                        }
                        for note in pending.drain(..) {
                            close(channel, pitch, note, end);
                        }
                        false
                    });
                }
                cc.insert((at, ch, data1), CcInput::new(ch, data1, at, data2));
            }
            _ => unreachable!("MIDI input only accepts notes and controllers"),
        }
    }
    for ((ch, pitch), pending) in held.pressed {
        for note in pending {
            close(ch, pitch, note, length);
        }
    }
    notes.sort_by_key(|note| note.start_pulse);
    Ok(MidiRecordedPass::new(
        start,
        length,
        notes,
        cc.into_values().collect(),
    ))
}

#[cfg(test)]
mod tests {
    use foil_project::{
        session::{
            Command, Session,
            midi::{MidiEdit, MidiOp},
        },
        time::{TempoPoint, TempoRate, Transition},
    };
    use rtrb::RingBuffer;

    use super::*;
    use crate::MidiInputSource;
    use crate::recording::{RecordSchedule, RecordingJournal, RecordingTrack, TakeStore};

    #[test]
    fn midi_record_overdub_releases_stay_with_their_own_pass() {
        const BEAT: u64 = 24_000;
        let directory = tempfile::tempdir().unwrap();
        let at = |frame| Time::from_frames(frame, 48_000).unwrap();
        let grid = RecordSchedule::new(Time::ZERO, Some(at(0)..at(BEAT)), None, 0, false)
            .compile(Session::empty().tempo(), 48_000)
            .unwrap();
        let route = MidiInputRoute {
            track: ChannelId::Track(1),
            source: MidiInputSource::ComputerKeyboard,
            channel: None,
            monitor: true,
            mode: MidiRecordMode::Merge,
        };
        let mut writer =
            MidiWriter::new(directory.path(), MidiSchedule::new(&route, &grid)).unwrap();
        let (mut input, mut tap) = RingBuffer::new(2);
        let (mut playback, mut queued) = RingBuffer::new(8);
        let now = Instant::now();
        for pass in 0..2 {
            let start = pass * BEAT;
            let (status, velocity) = if pass == 0 { (0x90, 96) } else { (0x80, 0) };
            input
                .push(MidiTapEvent {
                    frame: start + 100,
                    message: message(status, 60, velocity),
                })
                .ok()
                .unwrap();
            let dropped = writer
                .commit(
                    CommitBlock {
                        stream_frame: start,
                        midi_events: 1,
                        midi_reset: false,
                        playback_ns: 0,
                        frames: BEAT as usize,
                        writing: true,
                        callback_start: true,
                    },
                    &mut tap,
                    &mut playback,
                    now,
                )
                .unwrap();
            assert_eq!(dropped, 0);
        }
        let events: Vec<_> = std::iter::from_fn(|| queued.pop().ok())
            .map(|event| (event.layer, event.frame, event.message.status))
            .collect();
        assert_eq!(
            events,
            [
                (0, BEAT + 100, 0x90),
                (0, 2 * BEAT - 1, 0x80),
                (1, 2 * BEAT, 0x90),
                (1, 2 * BEAT + 100, 0x80),
            ]
        );
    }

    #[test]
    fn midi_record_mixed_recovery_uses_only_common_frames_and_preserves_the_longer_original() {
        for (wav_frames, midi_frames) in [(1000, 3000), (3000, 1000)] {
            let root = tempfile::tempdir().unwrap();
            let journal = RecordingJournal::new(root.path().join("recovery"));
            let mut session = Session::empty();
            session.execute(Command::AddAudioTrack).unwrap();
            let edit = MidiEdit::new(
                &session,
                vec![MidiOp::AddTrack {
                    name: "Piano".into(),
                    clips: Vec::new(),
                }],
            );
            session.execute(Command::Midi(edit)).unwrap();
            let route = MidiInputRoute {
                track: session.channels()[1].id(),
                channel: None,
                source: MidiInputSource::ComputerKeyboard,
                monitor: false,
                mode: MidiRecordMode::Merge,
            };
            let grid = RecordSchedule::new(Time::ZERO, None, None, 0, false)
                .compile(session.tempo(), 48_000)
                .unwrap();
            let layout = RecordingLayout::with_midi(
                48_000,
                vec![RecordingTrack::new(&session.channels()[0], 1).unwrap()],
                0,
                None,
                false,
                Some(MidiSchedule::new(&route, &grid)),
            )
            .unwrap();
            let mut store =
                TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
            store.write_block(&[&vec![0.25; wav_frames]]).unwrap();
            let (mut input, mut tap) = RingBuffer::new(2);
            let (mut playback, _) = RingBuffer::new(2);
            input
                .push(MidiTapEvent {
                    frame: 100,
                    message: message(0x90, 60, 90),
                })
                .ok()
                .unwrap();
            input
                .push(MidiTapEvent {
                    frame: midi_frames - 1,
                    message: message(0x80, 60, 0),
                })
                .ok()
                .unwrap();
            store
                .midi
                .as_mut()
                .unwrap()
                .commit(
                    CommitBlock {
                        stream_frame: 0,
                        midi_events: 2,
                        midi_reset: false,
                        playback_ns: 0,
                        frames: midi_frames as usize,
                        writing: true,
                        callback_start: true,
                    },
                    &mut tap,
                    &mut playback,
                    Instant::now(),
                )
                .unwrap();
            let stored = store.abandon().unwrap();
            let source_wav = stored.summary().files[0].path.clone();
            let source_midi = stored.registration().unwrap().midi_events_path().unwrap();
            let original = [&source_wav, &source_midi].map(|path| std::fs::read(path).unwrap());
            drop(stored);
            let stored = journal
                .leftovers()
                .pop()
                .unwrap()
                .unwrap()
                .recover()
                .unwrap();
            let summary = stored.summary();
            assert_eq!(summary.common_frames, 1000);
            assert_eq!(summary.midi_frames, Some(midi_frames));
            assert_eq!(summary.files[0].frames, 1000);
            let note = &summary.midi_passes[0].pass.notes()[0];
            assert_eq!((note.start_pulse, note.duration_pulses), (4, 36));
            assert_eq!(
                [&source_wav, &source_midi].map(|path| std::fs::read(path).unwrap()),
                original
            );
        }
    }

    #[test]
    fn tempo_map_midi_record_loop_passes_read_the_song_position_not_the_take_length() {
        const SECOND: u64 = 48_000;
        let at = |frame| Time::from_frames(frame, 48_000).unwrap();
        let point = |pulse, bpm| {
            TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold)
        };
        // 120 BPM until four seconds, then 60.
        let tempo = TempoMap::new(
            vec![point(0, 120.), point(7680, 60.)],
            TempoMap::audio().meters().to_vec(),
        )
        .unwrap();
        let schedule = RecordSchedule::new(
            Time::ZERO,
            Some(at(3 * SECOND)..at(5 * SECOND)),
            None,
            0,
            false,
        )
        .compile(&tempo, 48_000)
        .unwrap();
        let route = MidiInputRoute {
            track: ChannelId::Track(1),
            source: MidiInputSource::ComputerKeyboard,
            channel: None,
            monitor: false,
            mode: MidiRecordMode::Takes,
        };
        let midi = MidiSchedule::new(&route, &schedule);
        let layout = RecordingLayout::with_midi(
            48_000,
            Vec::new(),
            3 * SECOND,
            Some(2 * SECOND),
            true,
            Some(midi.clone()),
        )
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let mut writer = MidiWriter::new(directory.path(), midi).unwrap();
        let (mut input, mut tap) = RingBuffer::new(4);
        let (mut playback, _) = RingBuffer::new(4);
        for pass in 0..2 {
            let start = pass * 2 * SECOND;
            for (frame, status, velocity) in [(SECOND / 2, 0x90, 96), (3 * SECOND / 2, 0x80, 0)] {
                input
                    .push(MidiTapEvent {
                        frame: start + frame,
                        message: message(status, 60, velocity),
                    })
                    .ok()
                    .unwrap();
            }
            writer
                .commit(
                    CommitBlock {
                        stream_frame: start,
                        midi_events: 2,
                        midi_reset: false,
                        playback_ns: 0,
                        frames: 2 * SECOND as usize,
                        writing: true,
                        callback_start: true,
                    },
                    &mut tap,
                    &mut playback,
                    Instant::now(),
                )
                .unwrap();
        }
        writer.flush(true).unwrap();
        let summary = read_passes(directory.path(), &layout, &tempo, None).unwrap();
        let passes: Vec<_> = summary
            .passes
            .iter()
            .map(|recorded| {
                let note = &recorded.pass.notes()[0];
                (
                    recorded.pass.start_pulse(),
                    recorded.pass.length_pulses(),
                    note.start_pulse,
                    note.duration_pulses,
                )
            })
            .collect();
        assert_eq!(passes, [(5760, 2880, 960, 1440); 2]);
    }
}
