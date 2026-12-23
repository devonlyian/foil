//! The live spectrum of an effect window: what is shown, and the analysis that runs off the UI.

use super::EffectWindow;
use foil_audio::EffectMonitor;
use foil_dsp::spectrum::{FLOOR_DB, Spectrum};
use gpui_kit::{AppContext as _, Context};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

/// Frames a monitor keeps, enough for the longest analysis window.
const TAP_FRAMES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SpectrumMode {
    Off,
    Output,
    #[default]
    Both,
}

#[derive(Default)]
pub(crate) struct SpectrumView {
    mode: SpectrumMode,
    monitor: Option<Arc<EffectMonitor>>,
    /// Away while a job runs.
    analysis: Option<Box<Analysis>>,
    job: Option<gpui_kit::Task<()>>,
    input: Vec<f32>,
    output: Vec<f32>,
    /// Set while there is something to let fall, which keeps the app's clock running.
    falling: Rc<Cell<bool>>,
    last: Option<Instant>,
}

impl SpectrumView {
    pub(super) fn cycle(&mut self) {
        self.mode = match self.mode {
            SpectrumMode::Both => SpectrumMode::Off,
            SpectrumMode::Off => SpectrumMode::Output,
            SpectrumMode::Output => SpectrumMode::Both,
        };
        if self.mode == SpectrumMode::Off {
            self.job = None;
            self.analysis = None;
            self.clear();
        }
    }

    pub(super) fn mode(&self) -> SpectrumMode {
        self.mode
    }

    /// Levels before the effect; empty when there is nothing to draw.
    pub(super) fn input(&self) -> &[f32] {
        if self.mode == SpectrumMode::Both {
            &self.input
        } else {
            &[]
        }
    }

    /// Levels after the effect; empty when there is nothing to draw.
    pub(super) fn output(&self) -> &[f32] {
        &self.output
    }

    pub(super) fn falling(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.falling)
    }

    #[cfg(test)]
    pub(crate) fn monitor(&self) -> Option<&Arc<EffectMonitor>> {
        self.monitor.as_ref()
    }

    fn clear(&mut self) {
        self.input.clear();
        self.output.clear();
        self.last = None;
        self.falling.set(false);
    }
}

struct Analysis {
    rate_hz: u32,
    input: Spectrum,
    output: Spectrum,
    samples: Box<[[f32; 2]]>,
    input_levels: Vec<f32>,
    output_levels: Vec<f32>,
}

impl Analysis {
    fn new(rate_hz: u32) -> Self {
        Self {
            rate_hz,
            input: Spectrum::new(rate_hz),
            output: Spectrum::new(rate_hz),
            samples: vec![[0.; 2]; TAP_FRAMES].into_boxed_slice(),
            input_levels: Vec::new(),
            output_levels: Vec::new(),
        }
    }

    /// Without a monitor the input is silence, so the display falls.
    fn run(&mut self, monitor: Option<&EffectMonitor>, elapsed: Duration) {
        let frames = monitor.map_or(0, |monitor| monitor.input(&mut self.samples));
        let levels = self.input.update(&self.samples[..frames], elapsed);
        self.input_levels.clear();
        self.input_levels.extend_from_slice(levels);
        let frames = monitor.map_or(0, |monitor| monitor.output(&mut self.samples));
        let levels = self.output.update(&self.samples[..frames], elapsed);
        self.output_levels.clear();
        self.output_levels.extend_from_slice(levels);
    }

    fn silent(&self) -> bool {
        self.input_levels
            .iter()
            .chain(&self.output_levels)
            .all(|&level| level <= FLOOR_DB)
    }
}

impl EffectWindow {
    /// One clock tick. A new analysis starts only after the previous one has finished.
    pub(super) fn update_spectrum(
        &mut self,
        monitor: Option<Arc<EffectMonitor>>,
        rate_hz: Option<u32>,
        playing: bool,
        now: Instant,
        cx: &mut Context<Self>,
    ) {
        let spectrum = &mut self.spectrum;
        spectrum.monitor = monitor;
        let Some(rate_hz) = rate_hz else { return };
        // A stopped transport leaves old sound in the monitor, so only a playing one is read.
        let monitor = if playing {
            spectrum.monitor.clone()
        } else {
            None
        };
        if spectrum.mode == SpectrumMode::Off
            || spectrum.job.is_some()
            || (monitor.is_none() && !spectrum.falling.get())
        {
            return;
        }
        spectrum.falling.set(true);
        let elapsed = spectrum
            .last
            .replace(now)
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        let analysis = spectrum.analysis.take();
        let job = cx.background_spawn(async move {
            let mut analysis = analysis
                .filter(|analysis| analysis.rate_hz == rate_hz)
                .unwrap_or_else(|| Box::new(Analysis::new(rate_hz)));
            analysis.run(monitor.as_deref(), elapsed);
            (analysis, monitor.is_some())
        });
        spectrum.job = Some(cx.spawn(async move |view, cx| {
            let (mut analysis, heard) = job.await;
            view.update(cx, |view, cx| {
                let spectrum = &mut view.spectrum;
                spectrum.job = None;
                if !heard && analysis.silent() {
                    spectrum.clear();
                } else {
                    std::mem::swap(&mut spectrum.input, &mut analysis.input_levels);
                    std::mem::swap(&mut spectrum.output, &mut analysis.output_levels);
                }
                spectrum.analysis = Some(analysis);
                cx.notify();
            })
            .ok();
        }));
    }
}
