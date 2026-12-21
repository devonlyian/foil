use std::{ops::Range, sync::Arc};

use crate::{
    ProjectPlan, SourceOpener,
    render::{Coefficients, OfflineMix},
    streaming::{PAGE_FRAMES, PageReader, Prepared},
};

#[derive(Debug)]
pub(crate) enum RangeError {
    Cancelled,
    Media(String),
    Effects(String),
    NonFinite { seconds: f64 },
}

/// One finite, half-open range of the playback mix at a fixed output rate.
pub(crate) struct RangeRender {
    reader: PageReader,
    mix: OfflineMix,
    block: Box<[[f32; 2]; PAGE_FRAMES]>,
    frames: Range<u64>,
    at: u64,
    latency: u64,
    has_routing: bool,
    peak: f32,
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
            Arc::new(Coefficients::new(&plan.mix)),
            &wanted,
        ) else {
            return Ok(None);
        };
        let mix = OfflineMix::new(rate_hz, &plan.mix).map_err(|error| {
            RangeError::Effects(format!(
                "Could not prepare Audio Unit routing for frames {}–{}: {error}",
                frames.start, frames.end
            ))
        })?;
        if !wanted() {
            return Ok(None);
        }
        let latency = mix.latency();
        let has_routing = !plan.mix.routing.is_empty();
        // Instruments and effects can retain history even when their latency is zero.
        let start = if plan.mix.routing.has_active_devices() {
            0
        } else {
            frames.start
        };
        let end = frames.end.checked_add(latency).ok_or_else(|| {
            RangeError::Effects("The compensated render range is too long.".into())
        })?;
        let reader = PageReader::range(Arc::new(prepared), opener, start..end, plan.mix.tempo_bpm);
        Ok(Some(Self {
            reader,
            mix,
            block: Box::new([[0.; 2]; PAGE_FRAMES]),
            at: frames.start,
            frames,
            latency,
            has_routing,
            peak: 0.,
            rate_hz,
        }))
    }

    pub const fn done_frames(&self) -> u64 {
        self.at - self.frames.start
    }

    pub fn next(&mut self, wanted: impl Fn() -> bool) -> Result<Option<&[[f32; 2]]>, RangeError> {
        let remaining = self.frames.end - self.at;
        if remaining == 0 {
            return Ok(None);
        }
        let (skip, len) = loop {
            if !wanted() {
                return Err(RangeError::Cancelled);
            }
            let Some(page) = self.reader.next_page().map_err(RangeError::Media)? else {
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
        let block = &self.block[skip..len];
        for (index, &[l, r]) in block.iter().enumerate() {
            if !l.is_finite() || !r.is_finite() {
                return Err(RangeError::NonFinite {
                    seconds: (self.at + index as u64) as f64 / f64::from(self.rate_hz),
                });
            }
            if self.has_routing {
                self.peak = self.peak.max(l.abs()).max(r.abs());
            }
        }
        self.at += block.len() as u64;
        Ok(Some(block))
    }

    pub fn peak(&self) -> f32 {
        if self.has_routing {
            self.peak
        } else {
            self.mix.peak()
        }
    }
}
