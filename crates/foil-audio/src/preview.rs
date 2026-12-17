use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use foil_dsp::resample::RateReader;
use foil_project::{session::SourceInfo, time::Time};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::{SourceError, frame_at, project::checked_wav, ticks_at};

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

#[derive(Default)]
pub(crate) struct PreviewGate {
    generation: AtomicU64,
    gain: AtomicU32,
}

impl PreviewGate {
    pub fn advance(&self) -> u64 {
        self.generation.fetch_add(1, AcqRel) + 1
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Acquire)
    }

    pub fn set_gain(&self, db: f32) {
        self.gain.store(10_f32.powf(db / 20.).to_bits(), Release);
    }
}

#[derive(Clone)]
pub(crate) struct PreviewRequest {
    pub generation: u64,
    pub source: Arc<SourceInfo>,
    pub rate_hz: u32,
    pub start: Time,
    pub looping: bool,
    pub playing: bool,
}

impl PreviewRequest {
    pub fn status(&self) -> PreviewStatus {
        let total_frames = Time::from_frames(self.source.total_frames(), self.source.rate_hz())
            .map_or(0, |duration| frame_at(duration.ticks(), self.rate_hz));
        PreviewStatus {
            generation: self.generation,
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
            error: Some(format!("{}: {reason}", self.source.path().display()).into()),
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

    pub fn add(&mut self, gate: &PreviewGate, out: &mut [[f32; 2]]) {
        let generation = gate.generation();
        if !self.has_audio(generation) {
            return;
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
    }
}

struct Reader {
    request: PreviewRequest,
    reader: RateReader,
    next: u64,
}

impl Reader {
    fn open(request: PreviewRequest) -> Result<Self, SourceError> {
        let reader = RateReader::new(checked_wav(&request.source)?, request.rate_hz)?;
        let next = frame_at(request.start.ticks(), request.rate_hz);
        Ok(Self {
            request,
            reader,
            next,
        })
    }

    fn read(&mut self) -> Result<Option<Block>, SourceError> {
        let total = self.reader.output_frame_count();
        if self.next >= total {
            if self.request.looping && total != 0 {
                self.next = 0;
            } else {
                return Ok(None);
            }
        }
        let mut block = Block {
            generation: self.request.generation,
            first: self.next,
            total,
            len: 0,
            looping: self.request.looping,
            samples: [[0.; 2]; FRAMES],
        };
        while block.len < FRAMES {
            let read = self
                .reader
                .read_at(self.next, &mut block.samples[block.len..])?;
            if block.samples[block.len..block.len + read]
                .iter()
                .flatten()
                .any(|sample| !sample.is_finite())
            {
                return Err("The WAV contains non-finite samples".into());
            }
            block.len += read;
            self.next += read as u64;
            if self.next != total || !block.looping {
                break;
            }
            self.next = 0;
            if read as u64 == total {
                // A whole short file already in this block can supply subsequent wraps.
                let period = block.len - read;
                while block.len < FRAMES {
                    let n = read.min(FRAMES - block.len);
                    block.samples.copy_within(period..period + n, block.len);
                    block.len += n;
                    self.next = n as u64 % total;
                }
            }
        }
        Ok(Some(block))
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

    fn set(&mut self, request: PreviewRequest) {
        self.reader = None;
        if !request.playing {
            return;
        }
        match Reader::open(request.clone()) {
            Ok(reader) => {
                let total = reader.reader.output_frame_count();
                self.shared.total.store(total, Relaxed);
                if total == 0 || !request.looping && reader.next >= total {
                    // Mark the generation separately so the callback remains the sole position writer.
                    self.shared.ready.store(request.generation, Release);
                } else {
                    self.reader = Some(reader);
                }
            }
            Err(error) => self.fail(&request, error),
        }
    }

    fn fill(&mut self, gate: &PreviewGate) -> bool {
        let Some(reader) = &mut self.reader else {
            return false;
        };
        let generation = reader.request.generation;
        if gate.generation() != generation {
            self.reader = None;
            return false;
        }
        if self.output.is_full() {
            return false;
        }
        match reader.read() {
            Ok(Some(block)) => {
                if gate.generation() == generation && self.output.push(block).is_ok() {
                    self.shared.ready.store(generation, Release);
                    true
                } else {
                    false
                }
            }
            Ok(None) => {
                self.reader = None;
                false
            }
            Err(error) => {
                if let Some(reader) = self.reader.take() {
                    self.fail(&reader.request, error);
                }
                false
            }
        }
    }
}

#[derive(Default)]
struct Inbox {
    stop: AtomicBool,
    request: Mutex<Option<PreviewRequest>>,
}

enum Worker {
    Idle(Option<Box<Pump>>),
    Background(Arc<Inbox>, JoinHandle<()>),
    Unavailable(Arc<str>),
    #[cfg(any(test, feature = "test-support"))]
    Manual(Box<Pump>),
}

fn spawn_worker(mut pump: Box<Pump>, gate: Arc<PreviewGate>, request: PreviewRequest) -> Worker {
    let inbox = Arc::new(Inbox {
        request: Mutex::new(Some(request)),
        ..Inbox::default()
    });
    let remote = Arc::clone(&inbox);
    match thread::Builder::new()
        .name("foil-file-preview".into())
        .spawn(move || {
            while !remote.stop.load(Acquire) {
                let request = remote
                    .request
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .take();
                if let Some(request) = request.filter(|r| r.generation == gate.generation()) {
                    pump.set(request);
                }
                if pump.fill(&gate) {
                    continue;
                }
                if pump.reader.is_some() {
                    thread::park_timeout(Duration::from_millis(2));
                } else {
                    thread::park();
                }
            }
        }) {
        Ok(thread) => Worker::Background(inbox, thread),
        Err(error) => {
            Worker::Unavailable(format!("Could not start the WAV preview reader: {error}").into())
        }
    }
}

pub(crate) struct PreviewDisk {
    shared: Arc<Shared>,
    worker: Worker,
    generation: u64,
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
        if self.generation != generation {
            self.generation = generation;
            let request = request.filter(|r| r.generation == generation).cloned();
            match &mut self.worker {
                Worker::Idle(pump) => {
                    if let Some(request) = request.filter(|r| r.playing)
                        && let Some(pump) = pump.take()
                    {
                        self.worker = spawn_worker(pump, Arc::clone(gate), request);
                    }
                }
                Worker::Unavailable(_) => {}
                Worker::Background(inbox, thread) => {
                    *inbox.request.lock().unwrap_or_else(|err| err.into_inner()) = request;
                    thread.thread().unpark();
                }
                #[cfg(any(test, feature = "test-support"))]
                Worker::Manual(pump) => {
                    if let Some(request) = request {
                        pump.set(request);
                    }
                }
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Worker::Manual(pump) = &mut self.worker {
            while pump.fill(gate) {}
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
            Worker::Background(_, thread) if thread.is_finished() => {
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
        if let Worker::Background(inbox, thread) = &self.worker {
            inbox.stop.store(true, Release);
            thread.thread().unpark();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioEngine, ExportDepth, ExportJob, ExportSettings, PlaybackState, probe_wav};
    use foil_dsp::wav::{SampleFormat, WavSpec, WavWriter};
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
}
