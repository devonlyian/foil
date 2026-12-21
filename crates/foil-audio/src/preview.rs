use std::{
    num::NonZeroU32,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use foil_dsp::{
    piano::{Piano, Voice},
    resample::RateReader,
};
use foil_project::{
    session::{ChannelId, SourceInfo, routing::AuState},
    time::Time,
};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::{
    MidiMessage, SourceError,
    au::{
        self, Cancellation, ChainConfig, ChainWorker, ComponentDescription, InstrumentEvent,
        UnitSpec,
    },
    frame_at,
    project::checked_wav,
    ticks_at,
};

const FRAMES: usize = 512;
const BLOCKS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewPhase {
    Opening,
    Playing,
    Ended,
    Fault,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PreviewStatus {
    pub generation: u64,
    pub note_track: Option<ChannelId>,
    pub rate_hz: u32,
    pub position_frames: u64,
    pub total_frames: u64,
    pub phase: PreviewPhase,
    pub error: Option<Arc<str>>,
}

impl PreviewStatus {
    pub fn position(&self) -> Time {
        Time::from_ticks(ticks_at(self.position_frames, self.rate_hz))
    }

    pub fn is_active(&self) -> bool {
        matches!(self.phase, PreviewPhase::Opening | PreviewPhase::Playing)
    }
}

struct Preparation {
    cancel: Cancellation,
    owner: Option<Arc<Inbox>>,
}

#[derive(Default)]
pub(crate) struct PreviewGate {
    generation: AtomicU64,
    rendered: AtomicU64,
    gain: AtomicU32,
    preparing: Mutex<Option<Arc<Preparation>>>,
}

impl PreviewGate {
    pub fn advance(&self) -> u64 {
        let mut preparing = self.preparing.lock().unwrap_or_else(|err| err.into_inner());
        let generation = self.generation.fetch_add(1, AcqRel) + 1;
        if let Some(preparation) = preparing.take() {
            preparation.cancel.cancel();
        }
        generation
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Acquire)
    }

    pub fn set_gain(&self, db: f32) {
        self.gain.store(10_f32.powf(db / 20.).to_bits(), Release);
    }

    pub fn note_preview_pending(&self, generation: u64) -> bool {
        self.rendered.load(Acquire) < generation
    }

    pub fn mark_rendered(&self, generation: u64) {
        if self.note_preview_pending(generation) {
            self.rendered.fetch_max(generation, Release);
        }
    }

    fn prepare<T>(
        &self,
        generation: u64,
        owner: Option<&Arc<Inbox>>,
        open: impl FnOnce(&Cancellation) -> Result<T, au::Error>,
    ) -> Result<T, au::Error> {
        let preparation = {
            let mut preparing = self.preparing.lock().unwrap_or_else(|err| err.into_inner());
            if self.generation() != generation
                || owner.is_some_and(|inbox| inbox.stop.load(Acquire))
            {
                return Err(au::Error::Cancelled);
            }
            let preparation = Arc::new(Preparation {
                cancel: Cancellation::default(),
                owner: owner.cloned(),
            });
            if let Some(previous) = preparing.replace(Arc::clone(&preparation)) {
                previous.cancel.cancel();
            }
            preparation
        };
        let result = open(&preparation.cancel);
        let mut preparing = self.preparing.lock().unwrap_or_else(|err| err.into_inner());
        if preparing
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &preparation))
        {
            preparing.take();
        }
        result
    }

    fn stop_worker(&self, inbox: &Arc<Inbox>) {
        inbox.stop.store(true, Release);
        let mut preparing = self.preparing.lock().unwrap_or_else(|err| err.into_inner());
        if preparing
            .as_ref()
            .and_then(|active| active.owner.as_ref())
            .is_some_and(|owner| Arc::ptr_eq(inbox, owner))
            && let Some(preparation) = preparing.take()
        {
            preparation.cancel.cancel();
        }
    }
}

#[derive(Clone)]
pub(crate) enum PreviewSource {
    Wav(Arc<SourceInfo>),
    Note {
        track: ChannelId,
        unit: Option<AuState>,
        note: MidiMessage,
        held: bool,
    },
}

#[derive(Clone)]
pub(crate) struct PreviewRequest {
    pub generation: u64,
    pub source: PreviewSource,
    pub rate_hz: u32,
    pub start: Time,
    pub looping: bool,
    pub playing: bool,
}

impl PreviewRequest {
    pub fn status(&self) -> PreviewStatus {
        let (note_track, total_frames) = match &self.source {
            PreviewSource::Wav(source) => (
                None,
                Time::from_frames(source.total_frames(), source.rate_hz())
                    .map_or(0, |duration| frame_at(duration.ticks(), self.rate_hz)),
            ),
            PreviewSource::Note { track, held, .. } => {
                (Some(*track), NoteTiming::new(self.rate_hz, *held).total)
            }
        };
        PreviewStatus {
            generation: self.generation,
            note_track,
            rate_hz: self.rate_hz,
            position_frames: frame_at(self.start.ticks(), self.rate_hz).min(total_frames),
            total_frames,
            phase: if self.playing {
                PreviewPhase::Opening
            } else {
                PreviewPhase::Ended
            },
            error: None,
        }
    }

    pub fn failed(&self, reason: impl std::fmt::Display) -> PreviewStatus {
        PreviewStatus {
            phase: PreviewPhase::Fault,
            error: Some(
                match &self.source {
                    PreviewSource::Wav(source) => format!("{}: {reason}", source.path().display()),
                    PreviewSource::Note {
                        unit: Some(unit), ..
                    } => {
                        format!("{}: {reason}", unit.name())
                    }
                    PreviewSource::Note { unit: None, .. } => reason.to_string(),
                }
                .into(),
            ),
            ..self.status()
        }
    }
}

struct Block {
    generation: u64,
    first: u64,
    total: u64,
    len: usize,
    looping: bool,
    samples: [[f32; 2]; FRAMES],
}

impl Block {
    fn position(&self, offset: usize) -> u64 {
        let at = self.first + offset as u64;
        if self.looping { at % self.total } else { at }
    }
}

#[derive(Default)]
struct Position {
    seq: AtomicU64,
    generation: AtomicU64,
    frame: AtomicU64,
    ended: AtomicBool,
}

impl Position {
    fn publish(&self, generation: u64, frame: u64, ended: bool) {
        self.seq.fetch_add(1, SeqCst);
        self.generation.store(generation, SeqCst);
        self.frame.store(frame, SeqCst);
        self.ended.store(ended, SeqCst);
        self.seq.fetch_add(1, SeqCst);
    }

    fn read(&self, generation: u64) -> Option<(u64, bool)> {
        let before = self.seq.load(SeqCst);
        let current = self.generation.load(SeqCst);
        let frame = self.frame.load(SeqCst);
        let ended = self.ended.load(SeqCst);
        (current == generation && before & 1 == 0 && self.seq.load(SeqCst) == before)
            .then_some((frame, ended))
    }
}

#[derive(Default)]
struct Shared {
    ready: AtomicU64,
    total: AtomicU64,
    failed: AtomicU64,
    failure: Mutex<Option<PreviewStatus>>,
    position: Position,
}

pub(crate) struct PreviewRender {
    ready: Consumer<Block>,
    shared: Arc<Shared>,
    offset: usize,
}

impl PreviewRender {
    pub fn discard_stale(&mut self, generation: u64) {
        // Old buffers are discarded in bounded work even when nothing new is playing.
        for _ in 0..BLOCKS {
            if !self
                .ready
                .peek()
                .is_ok_and(|block| block.generation < generation)
            {
                break;
            }
            if let Ok(chunk) = self.ready.read_chunk(1) {
                chunk.commit_all();
                self.offset = 0;
            }
        }
    }

    pub fn has_audio(&self, generation: u64) -> bool {
        self.shared.failed.load(Acquire) != generation
            && self
                .ready
                .peek()
                .is_ok_and(|block| block.generation == generation)
    }

    pub fn add(&mut self, gate: &PreviewGate, generation: u64, out: &mut [[f32; 2]]) -> bool {
        if gate.generation() != generation || !self.has_audio(generation) {
            return false;
        }
        let gain = f32::from_bits(gate.gain.load(Acquire));
        let mut written = 0;
        while written < out.len() && gate.generation() == generation {
            let Ok(block) = self.ready.peek() else { break };
            if block.generation != generation {
                break;
            }
            let count = (block.len - self.offset).min(out.len() - written);
            let next = self.offset + count;
            for (dst, src) in out[written..written + count]
                .iter_mut()
                .zip(&block.samples[self.offset..next])
            {
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            }
            let position = block.position(next);
            self.shared.position.publish(
                generation,
                position,
                !block.looping && position == block.total,
            );
            self.offset = next;
            written += count;
            if next == block.len
                && let Ok(chunk) = self.ready.read_chunk(1)
            {
                chunk.commit_all();
                self.offset = 0;
            }
        }
        written != 0
    }
}

enum ReadSource {
    Wav(Box<RateReader>),
    Note(Box<NoteReader>),
}

struct Reader {
    request: PreviewRequest,
    source: ReadSource,
    next: u64,
    total: u64,
}

impl Reader {
    fn open(
        request: PreviewRequest,
        previous: Option<Self>,
        gate: &PreviewGate,
        owner: Option<&Arc<Inbox>>,
    ) -> Result<Self, SourceError> {
        let next = frame_at(request.start.ticks(), request.rate_hz);
        let (source, total) = match &request.source {
            PreviewSource::Wav(source) => {
                drop(previous);
                let reader = RateReader::new(checked_wav(source)?, request.rate_hz)?;
                let total = reader.output_frame_count();
                (ReadSource::Wav(Box::new(reader)), total)
            }
            PreviewSource::Note {
                track,
                unit,
                note,
                held,
            } => {
                let timing = NoteTiming::new(request.rate_hz, *held);
                let previous =
                    previous.and_then(|reader| match (reader.request.source, reader.source) {
                        (PreviewSource::Note { track: old, .. }, ReadSource::Note(source))
                            if old == *track
                                && reader.request.rate_hz == request.rate_hz
                                && source.instrument.matches(unit.as_ref()) =>
                        {
                            Some(source)
                        }
                        _ => None,
                    });
                let generation = request.generation;
                let piano_voice = || {
                    let mut voice =
                        Voice::new(note.data1, note.data2, 0).expect("valid preview note");
                    voice.release_at(timing.off);
                    voice
                };
                let reader = if let Some(mut reader) = previous {
                    match &mut reader.instrument {
                        NoteInstrument::Au { host, .. } => {
                            gate.prepare(generation, owner, |cancel| {
                                host.adopt(cancel)?;
                                host.reset(generation)
                            })?;
                        }
                        NoteInstrument::Piano(_, voice) => *voice = piano_voice(),
                    }
                    reader.timing = timing;
                    reader.note = *note;
                    reader.cursor = NoteCursor::default();
                    reader
                } else {
                    let instrument = if let Some(unit) = unit {
                        gate.prepare(generation, owner, |cancel| {
                            NoteInstrument::open(unit, request.rate_hz, cancel)
                        })?
                    } else {
                        NoteInstrument::Piano(
                            Box::new(Piano::new(
                                NonZeroU32::new(request.rate_hz).expect("valid output rate"),
                            )),
                            piano_voice(),
                        )
                    };
                    Box::new(NoteReader {
                        instrument,
                        timing,
                        note: *note,
                        cursor: NoteCursor::default(),
                    })
                };
                (ReadSource::Note(reader), timing.total)
            }
        };
        Ok(Self {
            request,
            source,
            next,
            total,
        })
    }

    fn looping(&self) -> bool {
        self.request.looping && matches!(self.source, ReadSource::Wav(_))
    }

    fn ready(&self) -> bool {
        self.next < self.total || (self.looping() && self.total != 0)
    }

    fn read(
        &mut self,
        gate: &PreviewGate,
        owner: Option<&Arc<Inbox>>,
    ) -> Result<Option<Block>, SourceError> {
        let total = self.total;
        let looping = self.looping();
        if !self.ready() {
            return Ok(None);
        }
        if self.next >= total {
            self.next = 0;
        }
        let mut block = Block {
            generation: self.request.generation,
            first: self.next,
            total,
            len: 0,
            looping,
            samples: [[0.; 2]; FRAMES],
        };
        match &mut self.source {
            ReadSource::Wav(reader) => read_wav(reader, &mut self.next, &mut block)?,
            ReadSource::Note(reader) => {
                block.len = (total - self.next).min(FRAMES as u64) as usize;
                reader.read(
                    gate,
                    owner,
                    block.generation,
                    self.next,
                    &mut block.samples[..block.len],
                )?;
                self.next += block.len as u64;
            }
        }
        Ok(Some(block))
    }
}

fn read_wav(reader: &mut RateReader, next: &mut u64, block: &mut Block) -> Result<(), SourceError> {
    let total = block.total;
    while block.len < FRAMES {
        let read = reader.read_at(*next, &mut block.samples[block.len..])?;
        if block.samples[block.len..block.len + read]
            .iter()
            .flatten()
            .any(|sample| !sample.is_finite())
        {
            return Err("The WAV contains non-finite samples".into());
        }
        block.len += read;
        *next += read as u64;
        if *next != total || !block.looping {
            break;
        }
        *next = 0;
        if read as u64 == total {
            // A whole short file already in this block can supply subsequent wraps.
            let period = block.len - read;
            while block.len < FRAMES {
                let n = read.min(FRAMES - block.len);
                block.samples.copy_within(period..period + n, block.len);
                block.len += n;
                *next = n as u64 % total;
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct NoteTiming {
    off: u64,
    total: u64,
    fade: u64,
}

impl NoteTiming {
    fn new(rate_hz: u32, held: bool) -> Self {
        let frames = |ms: u64| u64::from(rate_hz) * ms / 1000;
        Self {
            off: frames(if held { 2000 } else { 200 }),
            total: frames(if held { 2000 } else { 300 }),
            fade: frames(5),
        }
    }

    fn gain(self, frame: u64) -> f32 {
        let remaining = self.total - frame;
        if remaining > self.fade {
            0.25
        } else {
            0.25 * (remaining - 1) as f32 / self.fade.saturating_sub(1).max(1) as f32
        }
    }
}

enum NoteInstrument {
    Piano(Box<Piano>, Voice),
    Au {
        unit: AuState,
        host: ChainWorker,
        latency: u64,
    },
}

impl NoteInstrument {
    fn matches(&self, requested: Option<&AuState>) -> bool {
        match (self, requested) {
            (Self::Piano(..), None) => true,
            (Self::Au { unit, .. }, Some(requested)) => {
                unit.key() == requested.key()
                    && unit.version() == requested.version()
                    && unit.state() == requested.state()
            }
            _ => false,
        }
    }

    fn open(unit: &AuState, rate_hz: u32, cancel: &Cancellation) -> Result<Self, au::Error> {
        let key = unit.key();
        let spec = UnitSpec::new(
            ComponentDescription::new(key.component_type, key.subtype, key.manufacturer),
            unit.version(),
            Arc::clone(unit.state()),
        );
        let config = ChainConfig::new(rate_hz, FRAMES as u32, false);
        let host = ChainWorker::prepare_cancellable(&[spec], config, cancel)?;
        let latency = (host.units()[0].latency_seconds * f64::from(rate_hz)).round();
        if !(0.0..=(32 * 1024 * 1024) as f64).contains(&latency) {
            return Err(au::Error::Invalid("Invalid plug-in latency."));
        }
        Ok(Self::Au {
            unit: unit.clone(),
            host,
            latency: latency as u64,
        })
    }
}

#[derive(Default)]
struct NoteCursor {
    frame: u64,
    sequence: u64,
}

impl NoteCursor {
    fn render(
        &mut self,
        host: &mut ChainWorker,
        generation: u64,
        timing: NoteTiming,
        note: MidiMessage,
        output: &mut [f32],
    ) -> Result<(), au::Error> {
        let len = (output.len() / 2) as u64;
        let mut events = [InstrumentEvent::default(); 2];
        let mut count = 0;
        if self.frame == 0 {
            events[count] = InstrumentEvent::new(0, note);
            count += 1;
        }
        if self.frame <= timing.off && timing.off < self.frame + len {
            events[count] = InstrumentEvent::new(
                (timing.off - self.frame) as u32,
                MidiMessage {
                    status: 0x80 | (note.status & 15),
                    data1: note.data1,
                    data2: 0,
                },
            );
            count += 1;
        }
        host.process_instrument(
            generation,
            self.sequence,
            self.frame,
            &events[..count],
            output,
        )?;
        self.frame += len;
        self.sequence += 1;
        Ok(())
    }
}

struct NoteReader {
    instrument: NoteInstrument,
    timing: NoteTiming,
    note: MidiMessage,
    cursor: NoteCursor,
}

impl NoteReader {
    fn read(
        &mut self,
        gate: &PreviewGate,
        owner: Option<&Arc<Inbox>>,
        generation: u64,
        first: u64,
        output: &mut [[f32; 2]],
    ) -> Result<(), au::Error> {
        let Self {
            instrument,
            timing,
            note,
            cursor,
        } = self;
        match instrument {
            NoteInstrument::Piano(piano, voice) => {
                let mut mono = [0.; FRAMES];
                piano.render_voice_add(voice, first, &mut mono[..output.len()], 1., None);
                for (dst, sample) in output.iter_mut().zip(mono) {
                    *dst = [sample * std::f32::consts::FRAC_1_SQRT_2; 2];
                }
            }
            NoteInstrument::Au { host, latency, .. } => {
                let start = first + *latency;
                if cursor.frame < start {
                    // Keep MIDI on the host timeline; render and discard reported latency
                    // and any portion before a resumed output's cursor.
                    gate.prepare(generation, owner, |cancel| {
                        host.adopt(cancel)?;
                        let mut discard = [0.; FRAMES * 2];
                        while cursor.frame < start {
                            let len = (start - cursor.frame).min(FRAMES as u64) as usize;
                            cursor.render(
                                host,
                                generation,
                                *timing,
                                *note,
                                &mut discard[..len * 2],
                            )?;
                        }
                        Ok(())
                    })?;
                }
                cursor.render(host, generation, *timing, *note, output.as_flattened_mut())?;
            }
        }
        for (offset, frame) in output.iter_mut().enumerate() {
            let gain = timing.gain(first + offset as u64);
            frame[0] *= gain;
            frame[1] *= gain;
        }
        Ok(())
    }
}

struct Pump {
    output: Producer<Block>,
    reader: Option<Reader>,
    shared: Arc<Shared>,
}

impl Pump {
    fn fail(&self, request: &PreviewRequest, error: impl std::fmt::Display) {
        *self
            .shared
            .failure
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(request.failed(error));
        self.shared.failed.store(request.generation, Release);
    }

    fn set(
        &mut self,
        request: Option<PreviewRequest>,
        gate: &PreviewGate,
        owner: Option<&Arc<Inbox>>,
    ) {
        let previous = self.reader.take();
        let Some(request) = request.filter(|r| r.playing) else {
            return;
        };
        match Reader::open(request.clone(), previous, gate, owner) {
            Ok(reader) => {
                if request.generation != gate.generation() {
                    return;
                }
                self.shared.total.store(reader.total, Relaxed);
                if !reader.ready() {
                    // Mark the generation separately so the callback remains the sole position writer.
                    self.shared.ready.store(request.generation, Release);
                }
                if reader.ready() || matches!(reader.source, ReadSource::Note(_)) {
                    self.reader = Some(reader);
                }
            }
            Err(error) if request.generation == gate.generation() => self.fail(&request, error),
            Err(_) => {}
        }
    }

    fn pending(&self, gate: &PreviewGate) -> bool {
        self.reader
            .as_ref()
            .is_some_and(|reader| reader.request.generation == gate.generation() && reader.ready())
    }

    fn fill(&mut self, gate: &PreviewGate, owner: Option<&Arc<Inbox>>) -> bool {
        if !self.pending(gate) || self.output.is_full() {
            return false;
        }
        let reader = self.reader.as_mut().expect("pending reader");
        let generation = reader.request.generation;
        match reader.read(gate, owner) {
            Ok(Some(block)) => {
                if !reader.ready() && matches!(reader.source, ReadSource::Wav(_)) {
                    self.reader = None;
                }
                if gate.generation() == generation && self.output.push(block).is_ok() {
                    self.shared.ready.store(generation, Release);
                    true
                } else {
                    false
                }
            }
            Ok(None) => false,
            Err(error) => {
                let reader = self.reader.take().expect("failed reader");
                if generation == gate.generation() {
                    self.fail(&reader.request, error);
                }
                false
            }
        }
    }
}

struct Update {
    generation: u64,
    request: Option<PreviewRequest>,
}

#[derive(Default)]
struct Inbox {
    stop: AtomicBool,
    update: Mutex<Option<Update>>,
}

enum Worker {
    Idle(Option<Box<Pump>>),
    Background(Arc<Inbox>, Arc<PreviewGate>, JoinHandle<()>),
    Unavailable(Arc<str>),
    #[cfg(any(test, feature = "test-support"))]
    Manual(Box<Pump>),
}

fn spawn_worker(mut pump: Box<Pump>, gate: &Arc<PreviewGate>, request: PreviewRequest) -> Worker {
    let inbox = Arc::new(Inbox {
        update: Mutex::new(Some(Update {
            generation: request.generation,
            request: Some(request),
        })),
        ..Inbox::default()
    });
    let remote = Arc::clone(&inbox);
    let signal = Arc::clone(gate);
    match thread::Builder::new()
        .name("foil-preview".into())
        .spawn(move || {
            while !remote.stop.load(Acquire) {
                let update = remote
                    .update
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .take();
                if let Some(update) =
                    update.filter(|update| update.generation == signal.generation())
                {
                    pump.set(update.request, &signal, Some(&remote));
                }
                if remote.stop.load(Acquire) {
                    break;
                }
                if pump.fill(&signal, Some(&remote)) {
                    continue;
                }
                if pump.pending(&signal) {
                    thread::park_timeout(Duration::from_millis(2));
                } else {
                    thread::park();
                }
            }
        }) {
        Ok(thread) => Worker::Background(inbox, Arc::clone(gate), thread),
        Err(error) => {
            Worker::Unavailable(format!("Could not start the preview reader: {error}").into())
        }
    }
}

pub(crate) struct PreviewDisk {
    shared: Arc<Shared>,
    worker: Worker,
    generation: u64,
    accepted_request: bool,
}

impl PreviewDisk {
    pub fn new(manual: bool) -> (Self, PreviewRender) {
        let (output, ready) = RingBuffer::new(BLOCKS);
        let shared = Arc::new(Shared::default());
        let pump = Box::new(Pump {
            output,
            reader: None,
            shared: Arc::clone(&shared),
        });
        let worker = if manual {
            #[cfg(any(test, feature = "test-support"))]
            {
                Worker::Manual(pump)
            }
            #[cfg(not(any(test, feature = "test-support")))]
            unreachable!("manual backend requires test support")
        } else {
            Worker::Idle(Some(pump))
        };
        (
            Self {
                shared: Arc::clone(&shared),
                worker,
                generation: 0,
                accepted_request: false,
            },
            PreviewRender {
                ready,
                shared,
                offset: 0,
            },
        )
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn apply(&mut self, gate: &Arc<PreviewGate>, request: Option<&PreviewRequest>) {
        let generation = gate.generation();
        let request = request.filter(|r| r.generation == generation);
        // The gate advances before publication. An empty update stops the previous reader
        // but leaves room for a matching request; it never displaces an accepted request.
        if self.generation != generation || (!self.accepted_request && request.is_some()) {
            self.generation = generation;
            self.accepted_request = request.is_some();
            let request = request.cloned();
            match &mut self.worker {
                Worker::Idle(pump) => {
                    if let Some(request) = request.filter(|r| r.playing)
                        && let Some(pump) = pump.take()
                    {
                        self.worker = spawn_worker(pump, gate, request);
                    }
                }
                Worker::Unavailable(_) => {}
                Worker::Background(inbox, _, thread) => {
                    *inbox.update.lock().unwrap_or_else(|err| err.into_inner()) = Some(Update {
                        generation,
                        request,
                    });
                    thread.thread().unpark();
                }
                #[cfg(any(test, feature = "test-support"))]
                Worker::Manual(pump) => pump.set(request, gate, None),
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Worker::Manual(pump) = &mut self.worker {
            while pump.fill(gate, None) {}
        }
    }

    pub fn status(&self, request: &PreviewRequest) -> PreviewStatus {
        let generation = request.generation;
        if self.shared.failed.load(Acquire) == generation
            && let Some(failure) = self
                .shared
                .failure
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .as_ref()
                .filter(|status| status.generation == generation)
        {
            return failure.clone();
        }
        match &self.worker {
            Worker::Unavailable(error) => return request.failed(error),
            Worker::Background(_, _, thread) if thread.is_finished() => {
                return request.failed("The preview reader stopped unexpectedly");
            }
            _ => {}
        }
        let mut status = request.status();
        if self.shared.ready.load(Acquire) == generation {
            status.total_frames = self.shared.total.load(Relaxed);
            status.position_frames = status.position_frames.min(status.total_frames);
            if let Some((position, ended)) = self.shared.position.read(generation) {
                status.position_frames = position;
                status.phase = if ended {
                    PreviewPhase::Ended
                } else {
                    PreviewPhase::Playing
                };
            } else if status.position_frames == status.total_frames
                && (!request.looping || status.total_frames == 0)
            {
                status.phase = PreviewPhase::Ended;
            }
        }
        status
    }
}

impl Drop for PreviewDisk {
    fn drop(&mut self) {
        if let Worker::Background(inbox, gate, thread) = &self.worker {
            gate.stop_worker(inbox);
            thread.thread().unpark();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioEngine, ExportDepth, ExportJob, ExportSettings, PlaybackState, probe_wav};
    use foil_dsp::{
        piano::VoiceBank,
        wav::{SampleFormat, WavSpec, WavWriter},
    };
    use foil_project::session::{Command, ImportBatch, Placement, Session};
    use std::{
        fs::{self, File},
        path::Path,
    };

    fn wave(path: &Path, rate: u32, frames: &[[f32; 2]]) -> SourceInfo {
        let mut writer = WavWriter::new(
            File::create(path).unwrap(),
            WavSpec {
                sample_rate_hz: rate,
                sample_format: SampleFormat::Float32,
                frame_count: frames.len() as u64,
            },
        )
        .unwrap();
        writer.write_frames(frames).unwrap();
        writer.finish().unwrap();
        probe_wav(path).unwrap()
    }

    fn export(session: &Session, path: &Path) -> Vec<u8> {
        ExportJob::prepare(
            session,
            &ExportSettings {
                range: None,
                rate_hz: 48_000,
                depth: ExportDepth::Float32,
            },
        )
        .unwrap()
        .start(path, None)
        .unwrap()
        .advance(u64::MAX)
        .unwrap()
        .finish()
        .unwrap();
        fs::read(path).unwrap()
    }

    #[test]
    fn preview_uses_an_independent_resampled_cursor_and_never_enters_export_or_meters() {
        let temp = tempfile::tempdir().unwrap();
        let mut session = Session::empty();
        let song = wave(&temp.path().join("Song.wav"), 48_000, &[[0.125; 2]; 4096]);
        let file = wave(&temp.path().join("Preview.wav"), 44_100, &[[0.25; 2]; 882]);
        session
            .execute(Command::Import(ImportBatch::new(
                session.origin(),
                session.revision(),
                vec![song],
                Time::ZERO,
                Placement::SeparateTracks,
            )))
            .unwrap();
        let before = export(&session, &temp.path().join("A.wav"));
        let (mut engine, mut out) = AudioEngine::with_manual_output(48_000).unwrap();
        engine.set_project(&session).unwrap();
        let at = Time::from_frames(64, 48_000).unwrap();
        engine.seek(at);
        out.pump();
        engine.start_preview(file, true, 0.).unwrap();
        out.pump();
        let mut pcm = [0.; 512];
        out.render(&mut pcm, 2);
        assert!(
            pcm[256..]
                .iter()
                .all(|&sample| (sample - 0.25).abs() < 0.002)
        );
        let status = engine.poll();
        assert_eq!(status.state, PlaybackState::Stopped);
        assert_eq!(status.position(), at);
        let preview = status.preview.unwrap();
        assert_eq!(
            (
                preview.rate_hz,
                preview.position_frames,
                preview.total_frames
            ),
            (48_000, 256, 960)
        );
        assert_eq!(preview.phase, PreviewPhase::Playing);
        assert!(status.meters.is_none());

        let playing_at = Time::from_frames(800, 48_000).unwrap();
        engine.seek_preview(playing_at).unwrap();
        out.render(&mut pcm[..2], 2);
        assert_eq!(&pcm[..2], &[0.; 2]);
        engine.play().unwrap();
        while out.pump() {}
        out.render(&mut pcm, 2);
        assert!(pcm[320..].iter().any(|&sample| sample > 0.35));
        let status = engine.poll();
        assert_eq!(status.position_frames, Some(64 + 256));
        assert_eq!(status.preview.unwrap().position_frames, (800 + 256) % 960);
        engine.set_preview(false, -6.).unwrap();
        out.pump();
        for _ in 0..5 {
            out.render(&mut pcm, 2);
            out.pump();
        }
        let status = engine.poll();
        assert_eq!(status.preview.unwrap().phase, PreviewPhase::Ended);
        out.render(&mut pcm, 2);
        assert!(pcm.iter().all(|&sample| (sample - 0.125).abs() < 0.002));
        assert_eq!(export(&session, &temp.path().join("B.wav")), before);
        assert_eq!(session.history().past().len(), 1);
    }

    #[test]
    fn preview_replacement_failure_and_panic_never_replay_queued_audio() {
        let temp = tempfile::tempdir().unwrap();
        let a = wave(&temp.path().join("A.wav"), 48_000, &[[0.25; 2]; 16]);
        let b = wave(&temp.path().join("B.wav"), 48_000, &[[-0.25; 2]; 16]);
        let (mut engine, mut out) = AudioEngine::with_manual_output(48_000).unwrap();
        let mut pcm = [0.; 64];
        engine.start_preview(a.clone(), true, 0.).unwrap();
        out.pump();
        out.render(&mut pcm, 2);
        assert_eq!(pcm, [0.25; 64]);
        engine.start_preview(b.clone(), false, 0.).unwrap();
        out.render(&mut pcm, 2);
        assert_eq!(pcm, [0.; 64]);
        out.pump();
        out.render(&mut pcm, 2);
        assert_eq!(&pcm[..32], &[-0.25; 32]);
        assert_eq!(&pcm[32..], &[0.; 32]);
        assert_eq!(engine.poll().preview.unwrap().phase, PreviewPhase::Ended);

        fs::remove_file(b.path()).unwrap();
        engine.start_preview(b, true, 0.).unwrap();
        out.pump();
        let failed = engine.poll().preview.unwrap();
        assert_eq!(failed.phase, PreviewPhase::Fault);
        assert!(failed.error.unwrap().contains("B.wav"));
        assert_eq!(engine.poll().state, PlaybackState::Stopped);

        engine.start_preview(a, true, 0.).unwrap();
        out.pump();
        engine.panic_output();
        out.render(&mut pcm, 2);
        assert_eq!(pcm, [0.; 64]);
        assert!(engine.poll().preview.is_none());
        engine.resume_output();
        out.pump();
        out.render(&mut pcm, 2);
        assert_eq!(pcm, [0.; 64]);
    }

    fn note_request(generation: u64, rate_hz: u32, pitch: u8, held: bool) -> PreviewRequest {
        PreviewRequest {
            generation,
            source: PreviewSource::Note {
                track: ChannelId::Track(1),
                unit: None,
                note: MidiMessage::from_bytes(&[0x92, pitch, 100]).unwrap(),
                held,
            },
            rate_hz,
            start: Time::ZERO,
            looping: false,
            playing: true,
        }
    }

    #[test]
    fn au_instrument_note_preview_piano_releases_at_200_ms_and_stops_at_300_ms() {
        let gate = Arc::new(PreviewGate::default());
        gate.set_gain(0.);
        let (mut disk, mut render) = PreviewDisk::new(true);
        let request = note_request(gate.advance(), 48_000, 60, false);
        let mut actual = vec![[0.; 2]; 14_401];
        // A callback size not aligned to the file reader's 512-frame blocks.
        for chunk in actual.chunks_mut(257) {
            disk.apply(&gate, Some(&request));
            render.add(&gate, request.generation, chunk);
        }
        let status = disk.status(&request);
        assert_eq!(status.note_track, Some(ChannelId::Track(1)));
        assert_eq!(status.position_frames, 14_400);
        assert_eq!(status.total_frames, 14_400);
        assert_eq!(status.phase, PreviewPhase::Ended);

        let piano = Piano::new(NonZeroU32::new(48_000).unwrap());
        let mut voice = VoiceBank::default();
        voice.note_on(&piano, 0, 2, 60, 100);
        let mut expected = vec![0.; 14_400];
        voice.render_add(&piano, 0, &mut expected[..9_600]);
        voice.note_off(9_600, 2, 60);
        voice.render_add(&piano, 9_600, &mut expected[9_600..]);
        assert!(
            actual[9_600..14_400]
                .iter()
                .any(|frame| frame[0].abs() > 0.001)
        );
        for (frame, (stereo, mono)) in actual.iter().zip(expected).enumerate() {
            let fade = (14_399 - frame).min(239) as f32 / 239.;
            let centered = mono * std::f32::consts::FRAC_1_SQRT_2 * 0.25 * fade;
            assert!((stereo[0] - centered).abs() < 1e-6, "frame {frame}");
            assert_eq!(stereo[0], stereo[1], "frame {frame}");
        }
        assert_eq!(actual[14_400], [0.; 2]);
    }

    #[test]
    fn au_instrument_preview_accepts_matching_publication_in_either_order() {
        let temp = tempfile::tempdir().unwrap();
        let frames = [[0.25; 2]; FRAMES * (BLOCKS + 1)];
        let source = Arc::new(wave(&temp.path().join("Preview.wav"), 48_000, &frames));
        for empty_first in [true, false] {
            let gate = Arc::new(PreviewGate::default());
            gate.set_gain(0.);
            let (mut disk, mut render) = PreviewDisk::new(true);
            let request = PreviewRequest {
                generation: gate.advance(),
                source: PreviewSource::Wav(Arc::clone(&source)),
                rate_hz: 48_000,
                start: Time::ZERO,
                looping: false,
                playing: true,
            };
            if empty_first {
                disk.apply(&gate, None);
                assert!(!render.has_audio(request.generation));
                disk.apply(&gate, Some(&request));
            } else {
                disk.apply(&gate, Some(&request));
                disk.apply(&gate, None);
            }

            // Read past the initial queue: a stale empty update must not stop the reader.
            for _ in 0..=BLOCKS {
                let mut pcm = [[0.; 2]; FRAMES];
                assert!(render.add(&gate, request.generation, &mut pcm));
                assert_eq!(pcm, [[0.25; 2]; FRAMES]);
                disk.apply(&gate, Some(&request));
            }
            assert_eq!(disk.status(&request).phase, PreviewPhase::Ended);
            // Reapplying the same mailbox request must not restart a finished preview.
            let mut pcm = [[0.; 2]; 1];
            assert!(!render.add(&gate, request.generation, &mut pcm));
        }
    }

    #[test]
    fn au_instrument_note_preview_replacement_and_stop_discard_held_pcm() {
        let gate = Arc::new(PreviewGate::default());
        gate.set_gain(0.);
        let (mut disk, mut render) = PreviewDisk::new(true);
        let held = note_request(gate.advance(), 44_100, 36, true);
        disk.apply(&gate, Some(&held));
        assert_eq!(disk.status(&held).total_frames, 88_200);

        let superseded = note_request(gate.advance(), 44_100, 48, true);
        disk.apply(&gate, None);
        let latest = note_request(gate.advance(), 44_100, 72, false);
        disk.apply(&gate, Some(&superseded));
        let mut pcm = [[0.; 2]; 256];
        assert!(!render.add(&gate, latest.generation, &mut pcm));
        assert_eq!(pcm, [[0.; 2]; 256]);
        render.discard_stale(latest.generation);
        disk.apply(&gate, Some(&latest));
        disk.apply(&gate, Some(&superseded));
        assert!(!render.add(&gate, held.generation, &mut pcm));
        assert!(!render.add(&gate, superseded.generation, &mut pcm));
        assert!(render.add(&gate, latest.generation, &mut pcm));
        let mut piano = VoiceBank::default();
        let instrument = Piano::new(NonZeroU32::new(44_100).unwrap());
        piano.note_on(&instrument, 0, 2, 72, 100);
        let mut expected = [0.; 256];
        piano.render_add(&instrument, 0, &mut expected);
        for (frame, expected) in pcm.iter().zip(expected) {
            let sample = expected * std::f32::consts::FRAC_1_SQRT_2 * 0.25;
            assert_eq!(*frame, [sample; 2]);
        }

        let stopped = gate.advance();
        disk.apply(&gate, None);
        disk.apply(&gate, Some(&latest));
        render.discard_stale(stopped);
        pcm.fill([0.; 2]);
        assert!(!render.add(&gate, stopped, &mut pcm));
        assert_eq!(pcm, [[0.; 2]; 256]);
    }

    #[test]
    fn au_instrument_note_preview_held_audio_fades_at_the_two_second_limit() {
        let gate = Arc::new(PreviewGate::default());
        gate.set_gain(0.);
        let (mut disk, mut render) = PreviewDisk::new(true);
        let mut held = note_request(gate.advance(), 48_000, 48, true);
        held.start = Time::from_frames(95_760, 48_000).unwrap();
        disk.apply(&gate, Some(&held));

        let mut pcm = [[0.; 2]; 241];
        assert!(render.add(&gate, held.generation, &mut pcm));
        assert_eq!(disk.status(&held).position_frames, 96_000);
        assert_eq!(disk.status(&held).phase, PreviewPhase::Ended);

        let piano = Piano::new(NonZeroU32::new(48_000).unwrap());
        let voice = Voice::new(48, 100, 0).unwrap();
        let mut raw = [0.; 240];
        piano.render_voice_add(&voice, 95_760, &mut raw, 1., None);
        assert!(raw[120..239].iter().any(|sample| sample.abs() > 0.000_001));
        for (i, (stereo, mono)) in pcm.iter().zip(raw).enumerate() {
            let gain = 0.25 * (239 - i) as f32 / 239.;
            assert_eq!(*stereo, [mono * std::f32::consts::FRAC_1_SQRT_2 * gain; 2]);
        }
        assert_eq!(pcm[240], [0.; 2]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn au_instrument_note_preview_cancels_preparation_when_superseded() {
        let gate = PreviewGate::default();
        let first = gate.advance();
        let (ready, registered) = std::sync::mpsc::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            let gate_ref = &gate;
            scope.spawn(move || {
                gate_ref
                    .prepare(first, None, |cancel| {
                        ready.send(()).unwrap();
                        resumed.recv_timeout(Duration::from_secs(2)).unwrap();
                        assert!(cancel.cancelled());
                        Ok(())
                    })
                    .unwrap();
            });
            registered.recv_timeout(Duration::from_secs(2)).unwrap();
            let next = gate.advance();
            resume.send(()).unwrap();
            assert!(matches!(
                gate.prepare(first, None, |_| panic!("stale host preparation started")),
                Err::<(), _>(au::Error::Cancelled)
            ));
            assert!(
                gate.prepare(next, None, |cancel| Ok(!cancel.cancelled()))
                    .unwrap()
            );
        });
    }
}
