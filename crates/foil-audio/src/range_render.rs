use std::{ops::Range, sync::Arc};

use crate::{
    ProjectPlan, SourceOpener,
    render::{Coefficients, OfflineMix},
    streaming::{PAGE_FRAMES, PageReader, Prepared},
};

#[derive(Debug)]
pub(crate) enum RangeError {
    Media(String),
    NonFinite { seconds: f64 },
}

/// One finite, half-open range of the playback mix at a fixed output rate.
pub(crate) struct RangeRender {
    reader: PageReader,
    mix: OfflineMix,
    block: Box<[[f32; 2]; PAGE_FRAMES]>,
    frames: Range<u64>,
    at: u64,
    rate_hz: u32,
}

impl RangeRender {
    pub fn prepare(
        plan: &ProjectPlan,
        opener: Arc<dyn SourceOpener>,
        frames: Range<u64>,
        rate_hz: u32,
        wanted: impl Fn() -> bool,
    ) -> Option<Self> {
        let prepared = Prepared::prepare(
            &plan.tracks,
            rate_hz,
            Arc::new(Coefficients::new(&plan.mix)),
            wanted,
        )?;
        let reader = PageReader::range(Arc::new(prepared), opener, frames.clone());
        Some(Self {
            reader,
            mix: OfflineMix::new(rate_hz),
            block: Box::new([[0.; 2]; PAGE_FRAMES]),
            at: frames.start,
            frames,
            rate_hz,
        })
    }

    pub const fn done_frames(&self) -> u64 {
        self.at - self.frames.start
    }

    pub fn next(&mut self) -> Result<Option<&[[f32; 2]]>, RangeError> {
        let remaining = self.frames.end - self.at;
        if remaining == 0 {
            return Ok(None);
        }
        let block = match self.reader.next_page().map_err(RangeError::Media)? {
            Some(page) => {
                let block = &mut self.block[..page.len];
                if !self.mix.mix(page, 0, block) {
                    return Err(RangeError::Media("The offline mix was not ready.".into()));
                }
                if let Some(index) = block
                    .iter()
                    .position(|[l, r]| !l.is_finite() || !r.is_finite())
                {
                    return Err(RangeError::NonFinite {
                        seconds: (self.at + index as u64) as f64 / f64::from(self.rate_hz),
                    });
                }
                block
            }
            // A comparison or export can extend beyond this version's last clip.
            None => {
                let block = &mut self.block[..remaining.min(PAGE_FRAMES as u64) as usize];
                block.fill([0.; 2]);
                block
            }
        };
        self.at += block.len() as u64;
        Ok(Some(block))
    }

    pub fn peak(&self) -> f32 {
        self.mix.peak()
    }
}
