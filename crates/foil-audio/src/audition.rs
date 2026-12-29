use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
    sync::{Arc, Mutex},
};

use foil_dsp::loudness::{LoudnessError, LoudnessMeasurement, LoudnessMeter, listening_gains};
use foil_project::{
    session::{ChannelId, Session},
    time::Time,
};

use crate::{
    AudioError, ClipSource, MediaKey, ProjectPlan, ReferenceAudio, ReferenceAudioError,
    SourceOpener, frame_at,
    project::{SessionMix, WavSources},
    range_render::{RangeError, RangeRender},
    routing::Node,
    streaming::{PAGE_FRAMES, Page},
};

pub(crate) const FRAME_BYTES: usize = 2 * size_of::<f32>();
pub(crate) type PcmBytes = [u8; PAGE_FRAMES * FRAME_BYTES];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuditionSide {
    #[default]
    A,
    B,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditionState {
    Buffering,
    Playing,
    Ended,
    Stopped,
    Fault,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditionStatus {
    pub generation: u64,
    pub state: AuditionState,
    /// Position of the next frame relative to the start of the comparison range.
    pub offset_frames: u64,
    /// The requested side; the output moves to it over five milliseconds.
    pub side: AuditionSide,
    /// Whether an output block containing any contribution from B was committed.
    pub heard_b: bool,
    pub failure: Option<Arc<str>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditionRate {
    pub rate_hz: u32,
    pub analysis_only: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum AuditionError {
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error("The comparison range has no output frames.")]
    EmptyRange,
    #[error("Neither version contains clips in the comparison range.")]
    Empty,
    #[error("Unsupported comparison sample rate: {0} Hz.")]
    Rate(u32),
    #[error("The comparison is too long to store.")]
    TooLong,
    #[error("The comparison was cancelled.")]
    Cancelled,
    #[error("{0}")]
    Media(String),
    #[error("{0}")]
    Effects(String),
    #[error("The comparison mix is not finite at {seconds:.3} s.")]
    NonFinite { seconds: f64 },
    #[error("Could not measure the comparison: {0}")]
    Loudness(#[from] LoudnessError),
    #[error("Could not access temporary comparison audio: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Reference(ReferenceAudioError),
}

impl From<ReferenceAudioError> for AuditionError {
    fn from(error: ReferenceAudioError) -> Self {
        match error {
            ReferenceAudioError::Cancelled => Self::Cancelled,
            error => Self::Reference(error),
        }
    }
}

impl From<RangeError> for AuditionError {
    fn from(error: RangeError) -> Self {
        match error {
            RangeError::Cancelled => Self::Cancelled,
            RangeError::Media(message) => Self::Media(message),
            RangeError::Effects(message) => Self::Effects(message),
            RangeError::NonFinite { seconds } => Self::NonFinite { seconds },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AuditionReport {
    pub original: [LoudnessMeasurement; 2],
    pub adjusted: [LoudnessMeasurement; 2],
    pub gains: [f32; 2],
    pub matched: bool,
}

/// Immutable audition files. Clone to retain a prepared result for another Listen.
#[derive(Clone)]
pub struct AuditionPair {
    audio: [Arc<SideAudio>; 2],
    rate_hz: u32,
    frames: u64,
    report: AuditionReport,
}

impl AuditionPair {
    pub const fn report(&self) -> AuditionReport {
        self.report
    }

    pub const fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    pub const fn frame_count(&self) -> u64 {
        self.frames
    }
}

pub(crate) struct SideAudio {
    // The cache and independent playback cursors can read the same unnamed file.
    // Seek/read are serialized only on disk workers, never on the output thread.
    file: Mutex<File>,
    pub(crate) measurement: LoudnessMeasurement,
}

impl SideAudio {
    fn read(&self, first: u64, bytes: &mut [u8]) -> io::Result<()> {
        let mut file = self.file.lock().unwrap_or_else(|err| err.into_inner());
        file.seek(SeekFrom::Start(first * FRAME_BYTES as u64))?;
        file.read_exact(bytes)
    }

    fn remeasure(
        &self,
        gain: f32,
        rate_hz: u32,
        frames: u64,
        bytes: &mut PcmBytes,
        cancelled: &impl Fn() -> bool,
        mut advance: impl FnMut(u64),
    ) -> Result<LoudnessMeasurement, AuditionError> {
        if gain == 1.0 {
            advance(frames);
            return Ok(self.measurement);
        }
        let mut meter = LoudnessMeter::new(rate_hz)?;
        let mut samples = Box::new([[0.; 2]; PAGE_FRAMES]);
        let mut first = 0;
        while first < frames {
            check_cancelled(cancelled)?;
            let count = (frames - first).min(PAGE_FRAMES as u64) as usize;
            read_samples(self, first, &mut samples[..count], gain, bytes)?;
            meter.add_frames(samples[..count].as_flattened())?;
            first += count as u64;
            advance(count as u64);
        }
        Ok(meter.finish()?)
    }
}

pub(crate) fn read_samples(
    audio: &SideAudio,
    first: u64,
    samples: &mut [[f32; 2]],
    gain: f32,
    bytes: &mut PcmBytes,
) -> io::Result<()> {
    let bytes = &mut bytes[..samples.len() * FRAME_BYTES];
    audio.read(first, bytes)?;
    for (sample, &encoded) in samples
        .as_flattened_mut()
        .iter_mut()
        .zip(bytes.as_chunks::<4>().0)
    {
        let value = f32::from_le_bytes(encoded) * gain;
        if !value.is_finite() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Non-finite audition sample",
            ));
        }
        *sample = value;
    }
    Ok(())
}

/// Stores one side and measures it on the way.
pub(crate) struct SideWriter {
    file: File,
    meter: LoudnessMeter,
}

impl SideWriter {
    pub(crate) fn new(rate_hz: u32) -> Result<Self, AuditionError> {
        Ok(Self {
            file: tempfile::tempfile()?,
            meter: LoudnessMeter::new(rate_hz)?,
        })
    }

    pub(crate) fn add(
        &mut self,
        block: &[[f32; 2]],
        bytes: &mut PcmBytes,
    ) -> Result<(), AuditionError> {
        let samples = block.as_flattened();
        self.meter.add_frames(samples)?;
        let buf = &mut bytes[..block.len() * FRAME_BYTES];
        for (encoded, &sample) in buf.as_chunks_mut::<4>().0.iter_mut().zip(samples) {
            *encoded = sample.to_le_bytes();
        }
        self.file.write_all(buf)?;
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<Arc<SideAudio>, AuditionError> {
        Ok(Arc::new(SideAudio {
            file: Mutex::new(self.file),
            measurement: self.meter.finish()?,
        }))
    }
}

struct SidePlan {
    plan: ProjectPlan,
    sources: Arc<WavSources>,
    relevant_media: HashSet<MediaKey>,
}

impl SidePlan {
    fn prepare(
        session: &Session,
        frames: &Range<u64>,
        rate_hz: u32,
        solo: Option<ChannelId>,
    ) -> Result<(Self, bool), AudioError> {
        let (mut plan, sources) = SessionMix::prepare_offline(session)?;
        let overlaps = |start, end| {
            let start = frame_at(start, rate_hz);
            let end = frame_at(end, rate_hz);
            start.max(frames.start) < end.min(frames.end)
        };
        // A soloed group plays every track whose output path runs through it.
        let soloed = |track| {
            solo.is_none_or(|id| {
                std::iter::successors(Some(ChannelId::Track(track)), |&at| {
                    let output = session.channel(at)?.output();
                    output.is_group().then_some(output)
                })
                .any(|at| at == id)
            })
        };
        let has_clips = plan.tracks.iter().any(|track| {
            soloed(track.id)
                && track
                    .clips
                    .iter()
                    .any(|clip| overlaps(clip.range_ticks.start, clip.range_ticks.end))
        });
        // Restrict, never override the session's mute/solo or Master. Removing silent
        // tracks also prevents their unavailable WAVs from being opened by PageReader.
        let (mut track_slot, mut clip_slot) = (0, 0);
        let (mut kept_tracks, mut kept_clips) = (0, 0);
        let mut remap = [None; crate::MAX_TRACKS];
        // Tracks that only the sidechains of other channels hear.
        let mut keyed = [false; crate::MAX_TRACKS];
        for insert in plan.mix.routing.inserts() {
            if let Some(Node::Source(slot)) = insert.key {
                keyed[slot] = true;
            }
        }
        plan.tracks.retain(|track| {
            let mut mix = plan.mix.tracks[track_slot];
            let end = clip_slot + track.clips.len();
            mix.audible &= soloed(track.id);
            let kept = !plan.mix.master.mute && (mix.audible || keyed[track_slot]);
            if kept {
                plan.mix.tracks[kept_tracks] = mix;
                if clip_slot != kept_clips {
                    plan.mix
                        .clip_gains_db
                        .copy_within(clip_slot..end, kept_clips);
                }
                remap[track_slot] = Some(kept_tracks);
                kept_tracks += 1;
                kept_clips += end - clip_slot;
            }
            track_slot += 1;
            clip_slot = end;
            kept
        });
        plan.mix.tracks.truncate(kept_tracks);
        plan.mix.clip_gains_db.truncate(kept_clips);
        let mut slot = 0;
        let mut active = false;
        plan.mix.automation.retain(|curve| {
            let keep = remap[slot].is_some();
            slot += 1;
            active |= keep && curve.is_active();
            keep
        });
        if !active {
            plan.mix.automation.clear();
        }
        slot = 0;
        plan.mix.routing.sources.retain(|_| {
            let keep = remap[slot].is_some();
            slot += 1;
            keep
        });
        slot = 0;
        plan.mix.routing.outputs.retain(|_| {
            let keep = remap[slot].is_some();
            slot += 1;
            keep
        });
        slot = 0;
        plan.mix.routing.instruments.retain(|_| {
            let keep = remap[slot].is_some();
            slot += 1;
            keep
        });
        if plan.mix.routing.instruments.iter().all(Option::is_none) {
            plan.mix.routing.instruments.clear();
        }
        plan.mix
            .routing
            .sends
            .retain_mut(|send| match &mut send.source {
                Node::Source(slot) => remap[*slot].is_some_and(|kept| {
                    *slot = kept;
                    true
                }),
                Node::Bus(_) => true,
            });
        for insert in plan.mix.routing.inserts_mut() {
            insert.key = insert.key.and_then(|node| match node {
                Node::Source(slot) => remap[slot].map(Node::Source),
                Node::Bus(_) => Some(node),
            });
        }
        let needs_history = plan.mix.routing.has_active_devices();
        let mut relevant_media = HashSet::new();
        for track in &plan.tracks {
            let mut incoming = 0;
            for clip in &track.clips {
                let [before, after] = clip.fades.crossfade.unwrap_or_default();
                if let ClipSource::Wav { media, .. } = clip.source
                    && (overlaps(
                        clip.range_ticks.start - incoming,
                        clip.range_ticks.end + after,
                    ) || needs_history
                        && frame_at(clip.range_ticks.start - incoming, rate_hz) < frames.end)
                {
                    relevant_media.insert(media);
                }
                incoming = before;
            }
        }
        Ok((
            Self {
                plan,
                sources: Arc::new(sources.require_online()),
                relevant_media,
            },
            has_clips,
        ))
    }

    fn same_mix(&self, other: &Self) -> bool {
        self.plan.mix.master == other.plan.mix.master
            && self.plan.mix.tracks == other.plan.mix.tracks
            && self.plan.mix.clip_gains_db == other.plan.mix.clip_gains_db
            && self.plan.mix.routing == other.plan.mix.routing
            && self.plan.mix.automation == other.plan.mix.automation
            && self.plan.mix.bus_automation == other.plan.mix.bus_automation
            && (self.plan.mix.tempo_bpm == other.plan.mix.tempo_bpm
                || (self.plan.mix.automation.is_empty()
                    && self.plan.mix.bus_automation.is_empty()
                    && !self.plan.mix.routing.has_active_devices()))
            && self.plan.tracks == other.plan.tracks
            && self.relevant_media == other.relevant_media
            && self
                .relevant_media
                .iter()
                .all(|&key| self.sources.same_source(&other.sources, key))
    }

    fn render(
        &self,
        frames: Range<u64>,
        rate_hz: u32,
        bytes: &mut PcmBytes,
        cancelled: &impl Fn() -> bool,
        mut advance: impl FnMut(u64),
    ) -> Result<Arc<SideAudio>, AuditionError> {
        let opener: Arc<dyn SourceOpener> = self.sources.clone();
        let mut render =
            RangeRender::prepare(&self.plan, opener, frames, rate_hz, || !cancelled())?
                .ok_or(AuditionError::Cancelled)?;
        let mut writer = SideWriter::new(rate_hz)?;
        loop {
            check_cancelled(cancelled)?;
            let Some(block) = render.next(|| !cancelled())? else {
                break;
            };
            writer.add(block, bytes)?;
            advance(block.len() as u64);
        }
        writer.finish()
    }
}

enum SideB {
    Mix(Box<SidePlan>),
    Reference {
        audio: Arc<ReferenceAudio>,
        start: Time,
    },
}

fn render_reference(
    audio: &ReferenceAudio,
    start: Time,
    frames: u64,
    rate_hz: u32,
    bytes: &mut PcmBytes,
    cancelled: &impl Fn() -> bool,
    mut advance: impl FnMut(u64),
) -> Result<Arc<SideAudio>, AuditionError> {
    let mut reader = audio.reader(rate_hz)?;
    let mut writer = SideWriter::new(rate_hz)?;
    let mut page = Box::new([[0.; 2]; PAGE_FRAMES]);
    let mut first = frame_at(start.ticks(), rate_hz);
    let end = first + frames;
    while first < end {
        check_cancelled(cancelled)?;
        let next = end.min(first + PAGE_FRAMES as u64);
        let block = &mut page[..(next - first) as usize];
        reader
            .read_window(first..next, block)
            .map_err(ReferenceAudioError::from)?;
        writer.add(block, bytes)?;
        advance(next - first);
        first = next;
    }
    writer.finish()
}

/// The frames of a comparison, if it can be prepared and stored.
fn listening_frames(range: &Range<Time>, rate_hz: u32) -> Result<Range<u64>, AuditionError> {
    if !crate::EXPORT_RATES_HZ.contains(&rate_hz) {
        return Err(AuditionError::Rate(rate_hz));
    }
    let frames = frame_at(range.start.ticks(), rate_hz)..frame_at(range.end.ticks(), rate_hz);
    if frames.is_empty() {
        return Err(AuditionError::EmptyRange);
    }
    if (frames.end - frames.start)
        .checked_mul(FRAME_BYTES as u64)
        .is_none()
    {
        return Err(AuditionError::TooLong);
    }
    Ok(frames)
}

/// Holds the last successful A render. Keep this with the background comparison worker;
/// replacing or dropping it can close the underlying temporary file.
#[derive(Default)]
pub struct AuditionCache(Option<CachedSide>);

struct CachedSide {
    plan: SidePlan,
    frames: Range<u64>,
    rate_hz: u32,
    audio: Arc<SideAudio>,
}

/// Captured, immutable comparison input; preparation does not open source audio.
pub struct AuditionJob {
    a: SidePlan,
    b: SideB,
    frames: Range<u64>,
    rate_hz: u32,
}

impl AuditionJob {
    pub fn prepare(
        a: &Session,
        b: &Session,
        range: Range<Time>,
        rate_hz: u32,
        solo: Option<ChannelId>,
    ) -> Result<Self, AuditionError> {
        let frames = listening_frames(&range, rate_hz)?;
        let (a, a_has_clips) = SidePlan::prepare(a, &frames, rate_hz, solo)?;
        let (b, b_has_clips) = SidePlan::prepare(b, &frames, rate_hz, solo)?;
        if !a_has_clips && !b_has_clips {
            return Err(AuditionError::Empty);
        }
        Ok(Self {
            a,
            b: SideB::Mix(Box::new(b)),
            frames,
            rate_hz,
        })
    }

    /// A is `range` of the song without mastering, B the same range with it.
    pub fn mastering(
        session: &Session,
        range: Range<Time>,
        rate_hz: u32,
    ) -> Result<Self, AuditionError> {
        // Without the stage both sides would be the same audio.
        if !session.mastering_on() {
            return Err(AudioError::Plan("Mastering is off.").into());
        }
        let mut job = Self::prepare(session, session, range, rate_hz, None)?;
        job.a.plan.mix.routing.mastering.clear();
        Ok(job)
    }

    /// A is `range` of the song, B is the reference from `start`. If the reference ends first,
    /// both end there.
    pub fn against_reference(
        session: &Session,
        range: Range<Time>,
        reference: Arc<ReferenceAudio>,
        start: Time,
        rate_hz: u32,
    ) -> Result<Self, AuditionError> {
        let mut frames = listening_frames(&range, rate_hz)?;
        let left = frame_at(reference.duration().ticks(), rate_hz)
            .saturating_sub(frame_at(start.ticks(), rate_hz));
        if left == 0 {
            return Err(AuditionError::EmptyRange);
        }
        frames.end = frames.end.min(frames.start + left);
        let (a, has_clips) = SidePlan::prepare(session, &frames, rate_hz, None)?;
        if !has_clips {
            return Err(AuditionError::Empty);
        }
        Ok(Self {
            a,
            b: SideB::Reference {
                audio: reference,
                start,
            },
            frames,
            rate_hz,
        })
    }

    /// Run on a background worker. Use a cancellation predicate tied to the UI request
    /// generation, and check that generation again before presenting a result.
    /// `progress(done, total)` counts rendering and loudness verification in frames.
    pub fn render(
        self,
        cache: &mut AuditionCache,
        cancelled: impl Fn() -> bool,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<AuditionPair, AuditionError> {
        check_cancelled(&cancelled)?;
        let frames = self.frames.end - self.frames.start;
        let total = frames * 4;
        let mut done = 0;
        let mut advance = |frames| {
            done += frames;
            progress(done, total);
        };
        let mut bytes = Box::new([0; PAGE_FRAMES * FRAME_BYTES]);
        let cached = cache.0.as_ref().filter(|cached| {
            cached.rate_hz == self.rate_hz
                && cached.frames == self.frames
                && self.a.same_mix(&cached.plan)
        });
        let a = if let Some(cached) = cached {
            for &key in &self.a.relevant_media {
                check_cancelled(&cancelled)?;
                self.a
                    .sources
                    .validate(key)
                    .map_err(|error| AuditionError::Media(error.to_string()))?;
            }
            advance(frames);
            Arc::clone(&cached.audio)
        } else {
            self.a.render(
                self.frames.clone(),
                self.rate_hz,
                &mut bytes,
                &cancelled,
                &mut advance,
            )?
        };
        let b = match &self.b {
            SideB::Mix(plan) => plan.render(
                self.frames.clone(),
                self.rate_hz,
                &mut bytes,
                &cancelled,
                &mut advance,
            )?,
            SideB::Reference { audio, start } => render_reference(
                audio,
                *start,
                frames,
                self.rate_hz,
                &mut bytes,
                &cancelled,
                &mut advance,
            )?,
        };
        let original = [a.measurement, b.measurement];
        let listening = listening_gains(original);
        let gains = listening.linear();
        let adjusted = [
            a.remeasure(
                gains[0],
                self.rate_hz,
                frames,
                &mut bytes,
                &cancelled,
                &mut advance,
            )?,
            b.remeasure(
                gains[1],
                self.rate_hz,
                frames,
                &mut bytes,
                &cancelled,
                advance,
            )?,
        ];
        check_cancelled(&cancelled)?;
        if cached.is_none() {
            cache.0 = Some(CachedSide {
                plan: self.a,
                frames: self.frames,
                rate_hz: self.rate_hz,
                audio: Arc::clone(&a),
            });
        }
        Ok(AuditionPair {
            audio: [a, b],
            frames,
            rate_hz: self.rate_hz,
            report: AuditionReport {
                original,
                adjusted,
                gains,
                matched: listening.verify(adjusted),
            },
        })
    }
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> Result<(), AuditionError> {
    if cancelled() {
        Err(AuditionError::Cancelled)
    } else {
        Ok(())
    }
}

/// The audition cursor runs on the same worker and produces pages into the same
/// SPSC queue as song playback. Both sides share page boundaries and loop offsets.
pub(crate) struct AuditionRead {
    pub epoch: u64,
    pub produced: usize,
    pub at_end: bool,
    pair: AuditionPair,
    looping: bool,
    at: u64,
    bytes: Box<PcmBytes>,
}

#[cfg(test)]
mod tests;

impl AuditionRead {
    pub fn new(epoch: u64, pair: AuditionPair, looping: bool) -> Self {
        Self {
            epoch,
            produced: 0,
            at_end: false,
            pair,
            looping,
            at: 0,
            bytes: Box::new([0; PAGE_FRAMES * FRAME_BYTES]),
        }
    }

    pub fn fill(&mut self, page: &mut Page) -> io::Result<()> {
        let frames = self.pair.frames;
        let len = if self.looping {
            PAGE_FRAMES
        } else {
            (frames - self.at).min(PAGE_FRAMES as u64) as usize
        };
        let tail = (frames - self.at).min(len as u64) as usize;
        let period = frames.min(len as u64) as usize;
        for ((samples, audio), gain) in [&mut page.samples, &mut page.auxiliary_samples]
            .into_iter()
            .zip(&self.pair.audio)
            .zip(self.pair.report.gains)
        {
            samples.resize(len, [0.; 2]);
            read_samples(audio, self.at, &mut samples[..tail], gain, &mut self.bytes)?;
            if tail < period {
                read_samples(audio, 0, &mut samples[tail..period], gain, &mut self.bytes)?;
            }
            // For short loops duplicate one period starting at entry phase, not
            // at zero: successive page starts need not align to the loop start.
            let mut written = period;
            while written < len {
                let count = written.min(len - written);
                samples.copy_within(..count, written);
                written += count;
            }
        }
        page.epoch = self.epoch;
        page.audition = true;
        page.first = self.at;
        page.len = len;
        page.loop_range = self.looping.then_some(0..frames);
        self.at += len as u64;
        if self.looping {
            self.at %= frames;
        }
        self.at_end = !self.looping && self.at == frames;
        page.next = self.at;
        page.eof = self.at_end;
        page.controls = None;
        page.retired_controls = None;
        page.layout_change = None;
        page.tempo_bpm = None;
        Ok(())
    }
}
