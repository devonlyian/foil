//! Pitch-preserving virtual PCM for a source whose song-time mapping is not one-to-one.
//!
//! The virtual media is rendered in one-second tiles. Each tile restarts the stretcher and is
//! warmed up, so its samples depend only on the tile index, never on the order of reads.

use std::{f32::consts::PI, ops::Range};

use foil_dsp::stretch::TimeStretch;
use foil_project::{session::timing::AudioWarp, time::Time};

use super::virtual_bounds;
use crate::{SourceError, SourceReader, signed_frame_at};

/// Output frames per stretcher call; mapping boundaries split calls further.
const CALL_FRAMES: usize = 128;
/// Largest supported input/output ratio of one call, enforced by `AudioWarp::validate_range`.
const MAX_RATIO: usize = 8;
const OVERLAP_MILLIS: u32 = 30;

pub(super) struct WarpReader {
    /// Virtual length in output frames.
    frames: u64,
    mode: Mode,
}

enum Mode {
    /// Virtual and original frames differ only by the origin.
    Direct {
        reader: Box<dyn SourceReader>,
        origin: u64,
    },
    Stretched(Box<Tiles>),
}

struct Tiles {
    renderer: Renderer,
    frames: u64,
    /// Core frames of one tile.
    core: usize,
    overlap: usize,
    /// The held tile: its core, then the lead-out blended into the next tile.
    tile: Vec<[f32; 2]>,
    index: Option<u64>,
    /// Lead-out of the previous tile while the held one is rendered.
    lead: Vec<[f32; 2]>,
}

struct Renderer {
    reader: Box<dyn SourceReader>,
    warp: AudioWarp,
    channels: u16,
    rate_hz: u32,
    /// Original output-rate frames that may be read.
    limits: Range<i128>,
    /// Absolute signed song frame of virtual frame zero.
    origin: i128,
    input: Vec<[f32; 2]>,
    output: [[f32; 2]; CALL_FRAMES],
}

impl WarpReader {
    /// `source` is the full file or the full take in original time. `reader` uses original
    /// output-rate coordinates.
    pub(super) fn new(
        reader: Box<dyn SourceReader>,
        warp: AudioWarp,
        channels: u16,
        rate_hz: u32,
        source: Range<Time>,
    ) -> Result<Self, SourceError> {
        warp.validate_range(source.clone())?;
        let bounds = virtual_bounds(&warp, &source)?;
        let origin = signed_frame_at(bounds.start, rate_hz);
        let frames = u64::try_from(signed_frame_at(bounds.end, rate_hz) - origin)?;
        let limits =
            i128::from(source.start.frame_at(rate_hz)?)..i128::from(source.end.frame_at(rate_hz)?);
        let mode = if warp.is_identity() {
            Mode::Direct {
                reader,
                origin: source.start.frame_at(rate_hz)?,
            }
        } else {
            let core = rate_hz as usize;
            let overlap = (rate_hz * OVERLAP_MILLIS / 1000) as usize;
            Mode::Stretched(Box::new(Tiles {
                renderer: Renderer {
                    reader,
                    warp,
                    channels,
                    rate_hz,
                    limits,
                    origin,
                    input: Vec::with_capacity(CALL_FRAMES * MAX_RATIO + 2),
                    output: [[0.; 2]; CALL_FRAMES],
                },
                frames,
                core,
                overlap,
                tile: Vec::with_capacity(core + overlap),
                index: None,
                lead: Vec::with_capacity(overlap),
            }))
        };
        Ok(Self { frames, mode })
    }
}

impl SourceReader for WarpReader {
    fn read_at(
        &mut self,
        first_output_frame: u64,
        out: &mut [[f32; 2]],
    ) -> Result<usize, SourceError> {
        self.read_cancellable(first_output_frame, out, &|| false)?
            .ok_or_else(|| "The source read was cancelled".into())
    }

    fn read_cancellable(
        &mut self,
        first_output_frame: u64,
        out: &mut [[f32; 2]],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<usize>, SourceError> {
        let remaining = self.frames.saturating_sub(first_output_frame);
        let count = out
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        if count == 0 {
            return Ok(Some(0));
        }
        let out = &mut out[..count];
        match &mut self.mode {
            Mode::Direct { reader, origin } => {
                reader.read_cancellable(*origin + first_output_frame, out, cancelled)
            }
            Mode::Stretched(tiles) => {
                let mut done = 0;
                while done < count {
                    let frame = first_output_frame + done as u64;
                    let index = frame / tiles.core as u64;
                    if !tiles.load(index, cancelled)? {
                        return Ok(None);
                    }
                    let offset = (frame % tiles.core as u64) as usize;
                    let take = (count - done).min(tiles.core - offset);
                    out[done..done + take].copy_from_slice(&tiles.tile[offset..offset + take]);
                    done += take;
                }
                Ok(Some(count))
            }
        }
    }
}

impl Tiles {
    /// Makes `index` the held tile. Returns false when cancelled.
    fn load(&mut self, index: u64, cancelled: &dyn Fn() -> bool) -> Result<bool, SourceError> {
        if self.index == Some(index) {
            return Ok(true);
        }
        if let Some(previous) = index.checked_sub(1) {
            if self.index != Some(previous) && !self.render(previous, cancelled)? {
                return Ok(false);
            }
            self.lead.clear();
            self.lead.extend_from_slice(&self.tile[self.core..]);
        } else {
            self.lead.clear();
        }
        if !self.render(index, cancelled)? {
            return Ok(false);
        }
        let length = self.lead.len() as f32;
        for (at, (out, lead)) in self.tile.iter_mut().zip(&self.lead).enumerate() {
            let fade_in = 0.5 - 0.5 * (PI * (at as f32 + 0.5) / length).cos();
            for channel in 0..2 {
                out[channel] = lead[channel] + (out[channel] - lead[channel]) * fade_in;
            }
        }
        self.index = Some(index);
        Ok(true)
    }

    /// Renders one tile without blending. The held tile is invalid until `load` finishes.
    fn render(&mut self, index: u64, cancelled: &dyn Fn() -> bool) -> Result<bool, SourceError> {
        self.index = None;
        let start = index * self.core as u64;
        let length = (self.frames - start).min((self.core + self.overlap) as u64) as usize;
        self.tile.clear();
        self.tile.resize(length, [0.; 2]);
        self.renderer.render(start, &mut self.tile, cancelled)
    }
}

impl Renderer {
    /// Fills `out` from virtual frame `first` with a freshly warmed stretcher.
    fn render(
        &mut self,
        first: u64,
        out: &mut [[f32; 2]],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, SourceError> {
        let mut stretch = TimeStretch::new(self.channels, self.rate_hz)?;
        let rate = f64::from(self.rate_hz);
        let warm_up = 2 * stretch.block_samples() as i128;
        let lead_in = stretch.input_latency() as i128;
        let delay = stretch.output_latency() as i128;
        // Positions count stretcher output; the frame for song position `y` leaves at `y + delay`.
        let wanted = self.origin + i128::from(first) + delay;
        let end = wanted + out.len() as i128;
        // Warm both analysis and synthesis windows. For slow playback two
        // output windows alone can contain less than one source window.
        let start = wanted - delay;
        let source_start = self.warp.source_seconds(start as f64 / rate);
        let analysis_start = self.warp.song_seconds(source_start - warm_up as f64 / rate);
        let mut position = (start - warm_up).min((analysis_start * rate).round() as i128);
        let mut consumed = self.input_boundary(position, lead_in);
        while position < end {
            if cancelled() {
                return Ok(false);
            }
            let mut next = end.min(position + CALL_FRAMES as i128);
            // Half a frame ahead, so a boundary that rounds onto `position` is not found again.
            if let Some(boundary) = self.warp.next_boundary((position as f64 + 0.5) / rate) {
                next = next.min((boundary * rate).round() as i128);
            }
            let frames = usize::try_from(next - position)?;
            if frames == 0 {
                return Err("Tempo boundary did not advance the virtual source".into());
            }
            let boundary = self.input_boundary(next, lead_in);
            if !self.fill_input(consumed..boundary, cancelled)? {
                return Ok(false);
            }
            // Only the silence past the validated source range can leave the supported ratios.
            let supported = (frames.div_ceil(MAX_RATIO) - 1)..=(frames * MAX_RATIO + 1);
            self.input.resize(
                self.input.len().clamp(*supported.start(), *supported.end()),
                [0.; 2],
            );
            stretch.push(&self.input, &mut self.output[..frames])?;
            let skip = (wanted - position).clamp(0, frames as i128) as usize;
            if skip < frames {
                let at = (position + skip as i128 - wanted) as usize;
                out[at..at + frames - skip].copy_from_slice(&self.output[skip..frames]);
            }
            position = next;
            consumed = boundary;
        }
        Ok(true)
    }

    /// Original frame up to which input is supplied when output reaches `position`. Rounding the
    /// cumulative mapping once keeps call sizes from accumulating drift.
    fn input_boundary(&self, position: i128, lead_in: i128) -> i128 {
        let rate = f64::from(self.rate_hz);
        (self.warp.source_seconds(position as f64 / rate) * rate).round() as i128 + lead_in
    }

    /// Loads original frames, silent outside the source limits.
    fn fill_input(
        &mut self,
        frames: Range<i128>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, SourceError> {
        self.input.clear();
        self.input
            .resize((frames.end - frames.start).max(0) as usize, [0.; 2]);
        let start = frames.start.max(self.limits.start);
        let end = frames.end.min(self.limits.end);
        if start >= end {
            return Ok(true);
        }
        let out = &mut self.input[(start - frames.start) as usize..(end - frames.start) as usize];
        let Some(read) = self
            .reader
            .read_cancellable(u64::try_from(start)?, out, cancelled)?
        else {
            return Ok(false);
        };
        if read != out.len() {
            return Err("The source ended before its declared range".into());
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
