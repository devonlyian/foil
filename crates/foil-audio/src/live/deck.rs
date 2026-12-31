//! One prepared backing track, streamed from disk in recycled pages.
//!
//! [`DeckRender`] belongs to the output callback and never reads, allocates or frees.
//! [`DeckReader`] belongs to a disk worker, which drives it with [`DeckReader::pump`].

use std::{
    io::{Read, Seek},
    ops::Range,
};

use foil_dsp::wav::WavReader;
use rtrb::{Consumer, Producer, RingBuffer};

use super::LiveAudioError;
use crate::streaming::{PAGE_COUNT, PAGE_FRAMES};

/// Pages buffered before consumption starts, unless the song ends first.
const PREROLL_PAGES: usize = 2;
/// Position changes the worker has not seen yet; a full queue is retried next block.
const COMMANDS: usize = 4;

struct Page {
    generation: u64,
    seek: u64,
    first: u64,
    len: usize,
    eof: bool,
    failed: bool,
    samples: [[f32; 2]; PAGE_FRAMES],
}

struct Command {
    seek: u64,
    frame: u64,
    looping: Option<Range<u64>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeckState {
    /// At frame zero, or waiting there for the first pages.
    Ready,
    Playing,
    Paused,
    /// Fading out before returning to frame zero.
    Stopping,
    Fault(DeckFault),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeckFault {
    Underrun,
    Read,
}

/// Creates both halves for a stereo WAV already rendered at the output rate.
pub(crate) fn deck<R: Read + Seek>(
    generation: u64,
    source: R,
    rate_hz: u32,
) -> Result<(DeckReader<R>, DeckRender), LiveAudioError> {
    let wav = WavReader::from_reader(source)
        .map_err(|error| LiveAudioError::Message(error.to_string()))?;
    let info = wav.info();
    if info.channels != 2 || info.sample_rate_hz != rate_hz || info.frame_count == 0 {
        return Err(LiveAudioError::Invalid);
    }
    let frames = info.frame_count;
    let (ready, pages) = RingBuffer::new(PAGE_COUNT);
    let (recycle, returned) = RingBuffer::new(PAGE_COUNT);
    let (commands, received) = RingBuffer::new(COMMANDS);
    let free = (0..PAGE_COUNT)
        .map(|_| {
            Box::new(Page {
                generation,
                seek: 0,
                first: 0,
                len: 0,
                eof: false,
                failed: false,
                samples: [[0.0; 2]; PAGE_FRAMES],
            })
        })
        .collect();
    Ok((
        DeckReader {
            wav,
            ready,
            returned,
            received,
            free,
            seek: 0,
            at: 0,
            looping: None,
            done: false,
        },
        DeckRender {
            generation,
            frames,
            minimum_loop: u64::from(rate_hz / 10),
            fade_frames: rate_hz / 50,
            pages,
            recycle,
            commands,
            page: None,
            offset: 0,
            seek: 0,
            unsent: false,
            position: 0,
            looping: None,
            state: DeckState::Ready,
            primed: false,
            prepared: false,
            fade: 0,
            ended: false,
        },
    ))
}

pub(crate) struct DeckReader<R> {
    wav: WavReader<R>,
    ready: Producer<Box<Page>>,
    returned: Consumer<Box<Page>>,
    received: Consumer<Command>,
    free: Vec<Box<Page>>,
    seek: u64,
    /// The next source frame to read.
    at: u64,
    looping: Option<Range<u64>>,
    /// The current position has nothing more to read: EOF or a failed read.
    done: bool,
}

impl<R: Read + Seek> DeckReader<R> {
    /// Fills at most one page. `Ok(false)` means there is nothing to do until the callback
    /// returns a page or moves. A read error is reported once, and also reaches the callback.
    pub(crate) fn pump(&mut self) -> Result<bool, LiveAudioError> {
        while let Ok(command) = self.received.pop() {
            self.seek = command.seek;
            self.at = command.frame;
            self.looping = command.looping;
            self.done = false;
        }
        while let Ok(page) = self.returned.pop() {
            // Within the capacity reserved by `deck`.
            self.free.push(page);
        }
        if self.done {
            return Ok(false);
        }
        let Some(mut page) = self.free.pop() else {
            return Ok(false);
        };
        page.seek = self.seek;
        page.first = self.at;
        page.len = 0;
        page.eof = false;
        page.failed = false;
        let result = self.fill(&mut page);
        page.failed = result.is_err();
        self.done = page.eof || page.failed;
        // There are only `PAGE_COUNT` pages, so the ring always has room.
        self.ready.push(page).ok();
        result.map(|()| true)
    }

    fn fill(&mut self, page: &mut Page) -> Result<(), LiveAudioError> {
        let frames = self.wav.info().frame_count;
        while page.len < PAGE_FRAMES {
            // A position before the loop plays its lead-in once.
            let wrap = self.looping.as_ref().filter(|range| self.at < range.end);
            let end = wrap.map_or(frames, |range| range.end);
            let count = (PAGE_FRAMES - page.len).min((end - self.at) as usize);
            let out = &mut page.samples[page.len..page.len + count];
            let read = self
                .wav
                .read_at(self.at, out.as_flattened_mut())
                .map_err(|error| LiveAudioError::Message(error.to_string()))?;
            if read != count {
                return Err(LiveAudioError::Message(
                    "The backing track is truncated".into(),
                ));
            }
            page.len += count;
            self.at += count as u64;
            if self.at == end {
                match wrap {
                    Some(range) => self.at = range.start,
                    None => {
                        page.eof = true;
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

pub(crate) struct DeckRender {
    generation: u64,
    frames: u64,
    minimum_loop: u64,
    fade_frames: u32,
    pages: Consumer<Box<Page>>,
    recycle: Producer<Box<Page>>,
    commands: Producer<Command>,
    page: Option<Box<Page>>,
    offset: usize,
    seek: u64,
    /// The worker has not been told about the latest position.
    unsent: bool,
    /// The next source frame to be heard.
    position: u64,
    looping: Option<Range<u64>>,
    state: DeckState,
    /// Enough pages of the current position are queued to start consuming.
    primed: bool,
    /// Has been primed once; Play is refused until then.
    prepared: bool,
    /// Frames left in the stop fade.
    fade: u32,
    ended: bool,
}

impl DeckRender {
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn state(&self) -> DeckState {
        self.state
    }

    /// Whether Play is accepted. False until the first pages of the song have arrived.
    pub(crate) fn prepared(&self) -> bool {
        self.prepared
    }

    pub(crate) fn position(&self) -> u64 {
        self.position
    }

    pub(crate) fn frames(&self) -> u64 {
        self.frames
    }

    pub(crate) fn loop_range(&self) -> Option<Range<u64>> {
        self.looping.clone()
    }

    /// Reports a natural end of the song once.
    pub(crate) fn take_ended(&mut self) -> bool {
        std::mem::take(&mut self.ended)
    }

    pub(crate) fn play(&mut self) -> bool {
        self.receive();
        let accepted = self.prepared
            && matches!(
                self.state,
                DeckState::Ready | DeckState::Paused | DeckState::Playing
            );
        if accepted {
            self.state = DeckState::Playing;
        }
        accepted
    }

    pub(crate) fn pause(&mut self) {
        if self.state == DeckState::Playing {
            self.state = DeckState::Paused;
        }
    }

    /// Fades a playing song out and rewinds; anything else rewinds at once.
    pub(crate) fn stop(&mut self) {
        match self.state {
            DeckState::Playing if self.primed => {
                self.state = DeckState::Stopping;
                self.fade = self.fade_frames;
            }
            DeckState::Stopping => {}
            _ => self.rewind(),
        }
    }

    /// Moves to `frame`, clamped to the song. Leaving the loop turns it off.
    pub(crate) fn seek(&mut self, frame: u64) {
        if self.state == DeckState::Stopping {
            self.rewind();
        }
        let frame = frame.min(self.frames);
        if self
            .looping
            .as_ref()
            .is_some_and(|range| !range.contains(&frame))
        {
            self.looping = None;
        }
        if matches!(self.state, DeckState::Ready | DeckState::Fault(_)) {
            self.state = DeckState::Paused;
        }
        self.locate(frame);
    }

    /// Turns the loop on or off. Turning it on moves to its start only from outside it.
    /// Returns false, changing nothing, for a range outside the song or shorter than 100 ms.
    pub(crate) fn set_loop(&mut self, looping: Option<Range<u64>>) -> bool {
        if looping.as_ref().is_some_and(|range| {
            range.end > self.frames
                || range.end.saturating_sub(range.start) < self.minimum_loop.max(1)
        }) {
            return false;
        }
        if looping == self.looping {
            return true;
        }
        if self.state == DeckState::Stopping {
            self.rewind();
        }
        let frame = match &looping {
            Some(range) if !range.contains(&self.position) => range.start,
            _ => self.position,
        };
        self.looping = looping;
        self.locate(frame);
        true
    }

    /// Reads again from the failed position, leaving the deck paused.
    pub(crate) fn retry(&mut self) {
        if matches!(self.state, DeckState::Fault(_)) {
            self.state = DeckState::Paused;
            self.locate(self.position);
        }
    }

    /// Overwrites `out` with the next backing frames, silent where nothing plays.
    /// `played` receives each sounding output index with its source frame.
    pub(crate) fn render(&mut self, out: &mut [[f32; 2]], mut played: impl FnMut(usize, u64)) {
        out.fill([0.0; 2]);
        self.receive();
        if !self.primed {
            return;
        }
        let mut written = 0;
        while written < out.len() && matches!(self.state, DeckState::Playing | DeckState::Stopping)
        {
            let Some(page) = self.page.take().or_else(|| self.next_page()) else {
                if self.state == DeckState::Stopping {
                    self.rewind();
                } else {
                    self.state = DeckState::Fault(DeckFault::Underrun);
                }
                return;
            };
            if page.failed {
                self.release(page);
                self.state = DeckState::Fault(DeckFault::Read);
                return;
            }
            let mut count = (page.len - self.offset).min(out.len() - written);
            if self.state == DeckState::Stopping {
                count = count.min(self.fade as usize);
            }
            let source = &page.samples[self.offset..self.offset + count];
            for (index, (out, &source)) in out[written..].iter_mut().zip(source).enumerate() {
                *out = source;
                if self.state == DeckState::Stopping {
                    self.fade -= 1;
                    let gain = self.fade as f32 / self.fade_frames as f32;
                    *out = source.map(|sample| sample * gain);
                }
                played(written + index, self.position);
                self.position += 1;
                if self
                    .looping
                    .as_ref()
                    .is_some_and(|range| range.end == self.position)
                {
                    self.position = self.looping.as_ref().map_or(0, |range| range.start);
                }
            }
            written += count;
            self.offset += count;
            let finished = self.offset == page.len;
            let ended = finished && page.eof;
            if finished {
                self.release(page);
            } else {
                self.page = Some(page);
            }
            if ended {
                self.ended = self.state == DeckState::Playing;
                self.rewind();
            } else if self.state == DeckState::Stopping && self.fade == 0 {
                self.rewind();
            }
        }
    }

    fn rewind(&mut self) {
        // The queue continues from `position`, so at zero it is already right, unless a
        // failed read ended it.
        let stale = self.position != 0 || matches!(self.state, DeckState::Fault(_));
        self.state = DeckState::Ready;
        if stale {
            self.locate(0);
        }
    }

    /// Discards what is buffered and asks the worker to read from `frame`.
    fn locate(&mut self, frame: u64) {
        // A seek can be the first command after preroll, before the first callback.
        self.receive();
        self.position = frame;
        self.seek += 1;
        self.offset = 0;
        self.primed = false;
        self.unsent = true;
        if let Some(page) = self.page.take() {
            self.release(page);
        }
        self.receive();
    }

    /// Sends a pending position, returns stale pages and notices when enough have arrived.
    pub(crate) fn receive(&mut self) {
        if self.unsent {
            self.unsent = self
                .commands
                .push(Command {
                    seek: self.seek,
                    frame: self.position,
                    looping: self.looping.clone(),
                })
                .is_err();
        }
        while self
            .pages
            .peek()
            .is_ok_and(|page| page.generation != self.generation || page.seek != self.seek)
        {
            if let Ok(page) = self.pages.pop() {
                self.release(page);
            }
        }
        if !self.primed
            && let Ok(front) = self.pages.peek()
            && (self.pages.slots() >= PREROLL_PAGES || front.eof || front.failed)
        {
            self.primed = true;
            if front.failed {
                self.state = DeckState::Fault(DeckFault::Read);
            } else {
                self.prepared = true;
            }
        }
    }

    fn next_page(&mut self) -> Option<Box<Page>> {
        self.offset = 0;
        self.pages.pop().ok()
    }

    fn release(&mut self, page: Box<Page>) {
        // The ring holds every page, so this cannot drop on the callback.
        self.recycle.push(page).ok();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor};

    use foil_dsp::wav::{SampleFormat, WavSpec, WavWriter};

    use super::*;

    const RATE: u32 = 48_000;

    /// A WAV whose left sample is its frame number.
    fn ramp(frames: usize) -> Cursor<Vec<u8>> {
        let samples: Vec<[f32; 2]> = (0..frames).map(|i| [i as f32, -(i as f32)]).collect();
        let mut writer = WavWriter::new(
            Cursor::new(Vec::new()),
            WavSpec {
                sample_rate_hz: RATE,
                frame_count: frames as u64,
                sample_format: SampleFormat::Float32,
            },
        )
        .unwrap();
        writer.write_frames(&samples).unwrap();
        let mut sink = writer.finish().unwrap();
        sink.set_position(0);
        sink
    }

    fn open(frames: usize) -> (DeckReader<Cursor<Vec<u8>>>, DeckRender) {
        deck(1, ramp(frames), RATE).unwrap()
    }

    fn pump(reader: &mut DeckReader<Cursor<Vec<u8>>>) {
        while reader.pump().unwrap() {}
    }

    fn block(render: &mut DeckRender, len: usize) -> Vec<f32> {
        let mut out = vec![[1.0; 2]; len];
        render.render(&mut out, |_, _| {});
        out.iter().map(|frame| frame[0]).collect()
    }

    fn span(range: Range<usize>) -> Vec<f32> {
        range.map(|frame| frame as f32).collect()
    }

    #[test]
    fn play_is_refused_until_prepared_and_never_queued() {
        let (mut reader, mut render) = open(10_000);
        assert!(!render.play());
        assert!(reader.pump().unwrap());
        assert!(!render.play());
        pump(&mut reader);
        assert_eq!(block(&mut render, 4), [0.0; 4]);
        assert!(render.play());
        assert_eq!(block(&mut render, 4), span(0..4));
    }

    #[test]
    fn end_of_song_rewinds_once_and_waits_for_play() {
        let (mut reader, mut render) = open(100);
        pump(&mut reader);
        assert!(render.play());
        let out = block(&mut render, 128);
        assert_eq!(out[..100], span(0..100));
        assert_eq!(out[100..], [0.0; 28]);
        assert!(render.take_ended());
        assert!(!render.take_ended());
        assert_eq!((render.state(), render.position()), (DeckState::Ready, 0));
        pump(&mut reader);
        assert_eq!(block(&mut render, 4), [0.0; 4]);
        assert!(render.play());
        assert_eq!(block(&mut render, 4), span(0..4));
    }

    #[test]
    fn pause_keeps_the_position_and_stop_fades_to_the_start() {
        let (mut reader, mut render) = open(20_000);
        pump(&mut reader);
        render.play();
        block(&mut render, 3000);
        render.pause();
        assert_eq!(block(&mut render, 2), [0.0; 2]);
        render.play();
        assert_eq!(block(&mut render, 2), span(3000..3002));
        render.stop();
        assert_eq!(render.state(), DeckState::Stopping);
        let out = block(&mut render, 1024);
        assert!(out[0] > 0.0 && out[0] < 3002.0);
        assert_eq!(out[959..], [0.0; 65]);
        assert_eq!((render.state(), render.position()), (DeckState::Ready, 0));
        assert!(!render.take_ended());
    }

    #[test]
    fn loop_wraps_without_a_gap_across_pages() {
        let (mut reader, mut render) = open(20_000);
        pump(&mut reader);
        assert!(!render.set_loop(Some(0..4799)));
        assert!(!render.set_loop(Some(16_000..20_001)));
        assert!(render.set_loop(Some(1000..5800)));
        assert_eq!(render.position(), 1000);
        render.play();
        pump(&mut reader);
        let out = block(&mut render, 9700);
        let expected: Vec<f32> = (0..9700).map(|i| (1000 + i % 4800) as f32).collect();
        assert_eq!(out, expected);
        assert_eq!(render.position(), 1100);
    }

    #[test]
    fn seeking_outside_the_loop_turns_it_off() {
        let (mut reader, mut render) = open(20_000);
        pump(&mut reader);
        render.set_loop(Some(0..4800));
        render.play();
        render.seek(10_000);
        assert_eq!(render.loop_range(), None);
        pump(&mut reader);
        assert_eq!(block(&mut render, 3), span(10_000..10_003));
    }

    #[test]
    fn rapid_seeks_only_play_the_latest_position() {
        let (mut reader, mut render) = open(100_000);
        pump(&mut reader);
        render.play();
        // More than the command queue holds, with no worker progress in between.
        for frame in 1..=10 {
            render.seek(frame * 5000);
        }
        assert_eq!(block(&mut render, 4), [0.0; 4]);
        pump(&mut reader);
        block(&mut render, 0);
        pump(&mut reader);
        assert_eq!(block(&mut render, 4), span(50_000..50_004));
    }

    #[test]
    fn starvation_faults_in_place_until_retried() {
        let (mut reader, mut render) = open(100_000);
        pump(&mut reader);
        render.play();
        let buffered = PAGE_FRAMES * PAGE_COUNT;
        let out = block(&mut render, buffered + 8);
        assert_eq!(out[buffered..], [0.0; 8]);
        assert_eq!(render.state(), DeckState::Fault(DeckFault::Underrun));
        assert_eq!(render.position(), buffered as u64);
        pump(&mut reader);
        assert!(!render.play());
        render.retry();
        pump(&mut reader);
        render.play();
        assert_eq!(block(&mut render, 2), span(buffered..buffered + 2));
    }

    /// Fails every read of sample data past the first 1000 bytes.
    struct Failing(Cursor<Vec<u8>>);

    impl io::Read for Failing {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.0.position() >= 1000 {
                return Err(io::Error::other("unplugged"));
            }
            self.0.read(out)
        }
    }

    impl Seek for Failing {
        fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn a_failed_read_faults_the_deck() {
        let (mut reader, mut render) = deck(1, Failing(ramp(10_000)), RATE).unwrap();
        assert!(reader.pump().is_err());
        assert!(!render.play());
        assert_eq!(render.state(), DeckState::Fault(DeckFault::Read));
    }
}
