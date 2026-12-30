use std::{ops::Range, sync::Arc};

use foil_project::session::{
    ChannelId, Session,
    print::{PrintPart, Tail},
};

use crate::{
    AudioError, EXPORT_RATES_HZ, ExportRange, ProjectPlan, SourceOpener, frame_at,
    project::SessionMix,
    render::{Coefficients, OfflineMix},
    routing::{Node, Stem},
    streaming::{PAGE_FRAMES, PageReader, Prepared},
};

/// A sample above this is still heard: -90 dBFS.
const TAIL_FLOOR: f32 = 3.162_277_7e-5;

#[derive(Debug)]
pub(crate) enum RangePlanError {
    Rate(u32),
    Audio(AudioError),
    MissingMedia { count: usize },
    Empty,
    EmptyRange,
}

/// One revision of the mix and the frames of it to render, prepared without I/O.
pub(crate) struct RangePlan {
    pub plan: ProjectPlan,
    pub opener: Arc<dyn SourceOpener>,
    pub frames: Range<u64>,
    /// Where a song or span ends. A tail follows it.
    pub content_end: u64,
}

impl RangePlan {
    pub fn prepare(
        session: &Session,
        range: &ExportRange,
        rate_hz: u32,
    ) -> Result<Self, RangePlanError> {
        if !EXPORT_RATES_HZ.contains(&rate_hz) {
            return Err(RangePlanError::Rate(rate_hz));
        }
        let (plan, opener) = SessionMix::prepare_offline(session).map_err(RangePlanError::Audio)?;
        // Playback renders offline media as silence; a render must not do that silently,
        // even when the clip lies outside the requested range.
        let missing = session
            .media_for_playback()
            .filter(|media| media.is_offline())
            .count();
        if missing != 0 {
            return Err(RangePlanError::MissingMedia { count: missing });
        }
        let end = Prepared::end_frame(&plan.tracks, rate_hz);
        if end == 0 {
            return Err(RangePlanError::Empty);
        }
        let (frames, content_end) = match range {
            ExportRange::Song { tail_seconds } => {
                let tail = u64::from(*tail_seconds) * u64::from(rate_hz);
                (0..end + tail, end)
            }
            ExportRange::Span(range) => {
                let end = frame_at(range.end.ticks(), rate_hz);
                (frame_at(range.start.ticks(), rate_hz)..end, end)
            }
        };
        if frames.start >= frames.end {
            return Err(RangePlanError::EmptyRange);
        }
        Ok(Self {
            plan,
            opener: Arc::new(opener),
            frames,
            content_end,
        })
    }

    /// What one printed file hears, as its only stem.
    pub fn for_print(
        session: &Session,
        part: &PrintPart,
        rate_hz: u32,
        tail: Tail,
    ) -> Result<Self, RangePlanError> {
        if !EXPORT_RATES_HZ.contains(&rate_hz) {
            return Err(RangePlanError::Rate(rate_hz));
        }
        let (plan, opener) =
            SessionMix::prepare_print(session, part).map_err(RangePlanError::Audio)?;
        let missing = opener.offline();
        if missing != 0 {
            return Err(RangePlanError::MissingMedia { count: missing });
        }
        let body = part
            .frames(rate_hz)
            .map_err(|error| RangePlanError::Audio(error.into()))?;
        if body.start >= body.end {
            return Err(RangePlanError::EmptyRange);
        }
        let tail = u64::from(tail.seconds()) * u64::from(rate_hz);
        let mut range = Self {
            plan,
            opener: Arc::new(opener),
            frames: body.start..body.end.saturating_add(tail),
            content_end: body.end,
        };
        range
            .add_stem(part.track(), false)
            .map_err(RangePlanError::Audio)?;
        Ok(range)
    }

    pub const fn frame_count(&self) -> u64 {
        self.frames.end - self.frames.start
    }

    /// Also renders what the mix hears of channel `id` after its effects, fader and pan.
    pub fn add_stem(&mut self, id: ChannelId, silent: bool) -> Result<(), AudioError> {
        let routing = &mut self.plan.mix.routing;
        let node = if id == ChannelId::Master {
            None
        } else {
            let mut sources = self.plan.tracks.iter();
            let source = sources.position(|track| ChannelId::Track(track.id) == id);
            let bus = routing.buses.iter().position(|bus| bus.id == id);
            let node = source.map(Node::Source).or(bus.map(Node::Bus));
            Some(node.ok_or(AudioError::Plan("A stem has no channel in the mix."))?)
        };
        routing.stems.push(Stem { node, silent });
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) enum RangeError {
    Cancelled,
    Media(String),
    Effects(String),
    NonFinite { seconds: f64 },
}

/// One finite, half-open range of the playback mix at a fixed output rate. Its outputs are the
/// stems of the plan, or the mix alone if there are none.
pub(crate) struct RangeRender {
    reader: PageReader,
    mix: OfflineMix,
    block: Box<[[f32; 2]; PAGE_FRAMES]>,
    frames: Range<u64>,
    at: u64,
    latency: u64,
    /// The part of the last page that `next` returned.
    kept: Range<usize>,
    /// Of each output.
    peaks: Vec<f32>,
    /// One past the last project frame above `TAIL_FLOOR` in any output.
    heard_until: u64,
    rate_hz: u32,
}

impl RangeRender {
    pub fn prepare(
        plan: &ProjectPlan,
        opener: Arc<dyn SourceOpener>,
        frames: Range<u64>,
        rate_hz: u32,
        wanted: impl Fn() -> bool,
    ) -> Result<Option<Self>, RangeError> {
        let Some(prepared) = Prepared::prepare(
            &plan.tracks,
            rate_hz,
            Arc::new(Coefficients::new(&plan.mix, rate_hz)),
            &wanted,
        ) else {
            return Ok(None);
        };
        let mix = OfflineMix::new(rate_hz, &plan.mix).map_err(|error| {
            RangeError::Effects(format!(
                "Could not prepare plug-in routing for frames {}–{}: {error}",
                frames.start, frames.end
            ))
        })?;
        if !wanted() {
            return Ok(None);
        }
        let latency = mix.latency();
        // Instruments and effects can retain history even when their latency is zero.
        let start = if plan.mix.routing.has_active_devices() {
            0
        } else {
            frames.start
        };
        let end = frames.end.checked_add(latency).ok_or_else(|| {
            RangeError::Effects("The compensated render range is too long.".into())
        })?;
        let reader = PageReader::range(Arc::new(prepared), opener, start..end);
        Ok(Some(Self {
            reader,
            mix,
            block: Box::new([[0.; 2]; PAGE_FRAMES]),
            at: frames.start,
            frames,
            latency,
            kept: 0..0,
            peaks: vec![0.; plan.mix.routing.stems.len().max(1)],
            heard_until: 0,
            rate_hz,
        }))
    }

    pub const fn done_frames(&self) -> u64 {
        self.at - self.frames.start
    }

    /// Renders the next block of every output and returns that of the mix.
    pub fn next(&mut self, wanted: impl Fn() -> bool) -> Result<Option<&[[f32; 2]]>, RangeError> {
        let remaining = self.frames.end - self.at;
        if remaining == 0 {
            return Ok(None);
        }
        let cancelled = || !wanted();
        let (skip, len) = loop {
            if cancelled() {
                return Err(RangeError::Cancelled);
            }
            let Some(page) = self.reader.next_page(&cancelled)? else {
                return Err(RangeError::Media(
                    "The offline reader ended before the requested range.".into(),
                ));
            };
            let block = &mut self.block[..page.len];
            if !self
                .mix
                .mix(page, 0, block)
                .map_err(|error| RangeError::Effects(error.to_string()))?
            {
                return Err(RangeError::Media("The offline mix was not ready.".into()));
            }
            let skip = (self.at + self.latency)
                .saturating_sub(page.first)
                .min(page.len as u64) as usize;
            if skip != page.len {
                break (skip, page.len);
            }
        };
        self.kept = skip..len;
        for index in 0..self.peaks.len() {
            let mut peak = self.peaks[index];
            let mut heard = 0;
            for (frame, &[l, r]) in self.output(index).iter().enumerate() {
                if !l.is_finite() || !r.is_finite() {
                    return Err(RangeError::NonFinite {
                        seconds: (self.at + frame as u64) as f64 / f64::from(self.rate_hz),
                    });
                }
                let level = l.abs().max(r.abs());
                peak = peak.max(level);
                if level > TAIL_FLOOR {
                    heard = frame + 1;
                }
            }
            self.peaks[index] = peak;
            if heard > 0 {
                self.heard_until = self.heard_until.max(self.at + heard as u64);
            }
        }
        self.at += self.kept.len() as u64;
        Ok(Some(&self.block[skip..len]))
    }

    /// What `next` rendered of one output.
    pub fn output(&self, index: usize) -> &[[f32; 2]] {
        let stem = self.mix.stems().get(index);
        let samples = stem.map_or(&self.block[..], |stem| &stem.samples);
        &samples[self.kept.clone()]
    }

    /// The largest absolute sample of each output so far, before any output clipping.
    pub fn peaks(&self) -> &[f32] {
        &self.peaks
    }

    pub const fn heard_until(&self) -> u64 {
        self.heard_until
    }
}
