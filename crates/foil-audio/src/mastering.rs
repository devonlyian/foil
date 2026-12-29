//! Finds the gain of the limiter at the end of mastering that brings the song to its target.

use std::sync::Arc;

use foil_dsp::{
    dynamics::{Limiter, LimiterQuality},
    loudness::{LoudnessMeasurement, LoudnessMeter},
};
use foil_project::session::{
    ChannelId, Param, Session,
    effects::{BuiltInEffect, EffectParameter},
};

use crate::{
    AnalysisError, AudioError, ExportRange,
    audition::{AuditionError, FRAME_BYTES, PcmBytes, SideAudio, SideWriter, read_samples},
    range_render::{RangeError, RangePlan, RangeRender},
    streaming::PAGE_FRAMES,
};

/// The limiter's Gain and Input each reach this far, in tenths of a dB.
const MAX_GAIN_TENTHS: i32 = 240;
/// The most gains that are tried.
const TRIALS: usize = 8;
/// A trial this close to the target ends the search, in LU.
const CLOSE_LU: f64 = 0.05;
/// How far below the ceiling the peaks of a mix are put to keep the limiter out of the way, in dB.
const HEADROOM_DB: f64 = 0.1;
/// The share of the progress that the render takes, and that each trial adds to it.
const RENDERED: f32 = 0.6;
const PER_TRIAL: f32 = 0.1;
const SEARCHED: f32 = 0.95;

/// Finds the limiter gain that brings the whole song to its target.
pub struct MasteringJob {
    /// The mix up to the limiter.
    range: RangePlan,
    rate_hz: u32,
    target: f32,
    ceiling: f32,
    release: f32,
    quality: LimiterQuality,
}

#[derive(Clone, Copy, Debug)]
pub struct MasteringMatch {
    /// For the limiter: negative goes to its Input, positive to its Gain.
    pub gain_db: f32,
    pub target_lufs: f32,
    pub output: LoudnessMeasurement,
    /// The most the limiter turns the song down.
    pub reduction_db: f32,
}

impl MasteringMatch {
    /// Within a tenth of an LU.
    pub fn reached(&self) -> bool {
        self.output
            .integrated_lufs()
            .is_some_and(|lufs| (lufs - f64::from(self.target_lufs)).abs() <= 0.1)
    }
}

impl MasteringJob {
    /// Captures one revision of the song, which must have mastering turned on.
    pub fn prepare(session: &Session, rate_hz: u32) -> Result<Self, AnalysisError> {
        if !session.mastering_on() {
            return Err(AudioError::Plan("Mastering is off.").into());
        }
        if session.silenced(ChannelId::Master) {
            return Err(AnalysisError::MasterMuted);
        }
        let mut range = RangePlan::prepare(session, &ExportRange::SONG, rate_hz)?;
        let missing = AudioError::Plan("Mastering has no limiter.");
        let Some(limiter) = range.plan.mix.routing.mastering.pop() else {
            return Err(missing.into());
        };
        let setting = |address| {
            BuiltInEffect::Limiter
                .parameter(address)
                .and_then(|parameter: EffectParameter| limiter.unit.setting(parameter))
        };
        let (Some(ceiling), Some(release), Some(quality), Some(target)) = (
            setting(1),
            setting(2),
            setting(3),
            session.value(Param::MasteringTarget),
        ) else {
            return Err(missing.into());
        };
        Ok(Self {
            range,
            rate_hz,
            target,
            ceiling,
            release,
            quality: if quality == 0. {
                LimiterQuality::Standard
            } else {
                LimiterQuality::HighQuality
            },
        })
    }

    /// Run on a background worker. `progress` goes from 0 towards 1. The result never has a
    /// true peak above the ceiling.
    pub fn run(
        self,
        cancelled: impl Fn() -> bool,
        mut progress: impl FnMut(f32),
    ) -> Result<MasteringMatch, AnalysisError> {
        let mut bytes = Box::new([0; PAGE_FRAMES * FRAME_BYTES]);
        let audio = self.render(&mut bytes, &cancelled, &mut progress)?;
        let target = f64::from(self.target);
        let input = audio
            .measurement
            .integrated_lufs()
            .ok_or(AnalysisError::Unmeasurable)?;

        let ceiling = f64::from(self.ceiling);
        // A gain that leaves the limiter next to nothing to do, rounded down.
        let quiet = ((ceiling - audio.measurement.true_peak_dbtp() - HEADROOM_DB) * 10.)
            .floor()
            .clamp(-f64::from(MAX_GAIN_TENTHS), f64::from(MAX_GAIN_TENTHS))
            as i32;
        let mut next = tenths(target - input);
        // The lowest gain whose true peak went over the ceiling.
        let mut over = MAX_GAIN_TENTHS + 1;
        let mut tried = [0; TRIALS];
        let mut previous: Option<(f64, f64)> = None;
        let mut best: Option<(f64, i32, MasteringMatch)> = None;
        for trial in 0..TRIALS {
            let gain = next.min(over - 1);
            if gain < -MAX_GAIN_TENTHS || tried[..trial].contains(&gain) {
                break;
            }
            tried[trial] = gain;
            let found = self.limit(&audio, gain as f32 / 10., &mut bytes, &cancelled)?;
            progress((RENDERED + PER_TRIAL * (trial + 1) as f32).min(SEARCHED));
            let lufs = found
                .output
                .integrated_lufs()
                .ok_or(AnalysisError::Unmeasurable)?;
            let error = target - lufs;
            let at = f64::from(gain) / 10.;
            // How much louder the output gets for each dB of gain, less while limiting.
            let slope = previous.map_or(1., |(gain, loudness)| {
                ((lufs - loudness) / (at - gain)).clamp(0.2, 1.)
            });
            previous = Some((at, lufs));
            if found.output.true_peak_dbtp() > ceiling {
                over = gain;
                // Halfway back to the best safe gain, once there is one.
                next = best
                    .as_ref()
                    .map_or(quiet, |&(_, safe, _)| (safe + gain).div_euclid(2));
                continue;
            }
            if best.as_ref().is_none_or(|&(distance, at, _)| {
                error.abs() < distance || error.abs() == distance && gain < at
            }) {
                best = Some((error.abs(), gain, found));
            }
            if error.abs() <= CLOSE_LU {
                break;
            }
            next = tenths(at + error / slope);
        }
        // It may have been cancelled during the last page or the last `progress`.
        if cancelled() {
            return Err(AnalysisError::Cancelled);
        }
        let Some((_, _, found)) = best else {
            return Err(AnalysisError::PeakCeiling);
        };
        Ok(found)
    }

    /// Renders the mix up to the limiter once, so that each trial only has to limit it.
    fn render(
        &self,
        bytes: &mut PcmBytes,
        cancelled: &impl Fn() -> bool,
        progress: &mut impl FnMut(f32),
    ) -> Result<Arc<SideAudio>, AnalysisError> {
        let mut render = RangeRender::prepare(
            &self.range.plan,
            Arc::clone(&self.range.opener),
            self.range.frames.clone(),
            self.rate_hz,
            || !cancelled(),
        )?
        .ok_or(RangeError::Cancelled)?;
        let mut writer = SideWriter::new(self.rate_hz).map_err(stored)?;
        let total = self.range.frame_count() as f64;
        loop {
            if cancelled() {
                return Err(AnalysisError::Cancelled);
            }
            let Some(block) = render.next(|| !cancelled())? else {
                break;
            };
            writer.add(block, bytes).map_err(stored)?;
            progress((render.done_frames() as f64 / total) as f32 * RENDERED);
        }
        writer.finish().map_err(stored)
    }

    /// The rendered mix through the limiter with `gain_db`, in time with its input.
    fn limit(
        &self,
        audio: &SideAudio,
        gain_db: f32,
        bytes: &mut PcmBytes,
        cancelled: &impl Fn() -> bool,
    ) -> Result<MasteringMatch, AnalysisError> {
        let mut limiter = Limiter::with_quality(self.rate_hz, self.quality);
        limiter.set(gain_db, self.ceiling, self.release);
        let mut meter = LoudnessMeter::new(self.rate_hz)?;
        let mut page = Box::new([[0.; 2]; PAGE_FRAMES]);
        let frames = self.range.frame_count();
        let latency = limiter.latency() as u64;
        let mut first = 0;
        // Silence after the last frame pushes the end of the song out of the limiter.
        while first < frames + latency {
            if cancelled() {
                return Err(AnalysisError::Cancelled);
            }
            let count = (frames + latency - first).min(PAGE_FRAMES as u64) as usize;
            let stored = frames.saturating_sub(first).min(count as u64) as usize;
            let block = &mut page[..count];
            read_samples(audio, first, &mut block[..stored], 1., bytes)?;
            block[stored..].fill([0.; 2]);
            limiter.process(block);
            let skip = latency.saturating_sub(first).min(count as u64) as usize;
            meter.add_frames(block[skip..].as_flattened())?;
            first += count as u64;
        }
        Ok(MasteringMatch {
            gain_db,
            target_lufs: self.target,
            output: meter.finish()?,
            // Adding zero turns the -0 of an idle limiter into 0.
            reduction_db: limiter.take_reduction_db() + 0.,
        })
    }
}

/// `gain_db` in tenths of a dB, as far as the limiter reaches.
fn tenths(gain_db: f64) -> i32 {
    (gain_db as f32 * 10.)
        .round()
        .clamp(-(MAX_GAIN_TENTHS as f32), MAX_GAIN_TENTHS as f32) as i32
}

/// A [`SideWriter`] can only fail to store or to measure.
fn stored(error: AuditionError) -> AnalysisError {
    match error {
        AuditionError::Io(error) => error.into(),
        AuditionError::Loudness(error) => error.into(),
        error => AnalysisError::Io(std::io::Error::other(error)),
    }
}

#[cfg(test)]
mod tests;
