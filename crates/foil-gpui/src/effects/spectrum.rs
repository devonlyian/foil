//! The live spectrum of an effect window: what is shown, and the analysis that runs off the UI.

use super::EffectWindow;
use foil_audio::EffectMonitor;
use foil_dsp::spectrum::{FLOOR_DB, Spectrum, possible_masking};
use foil_project::session::ChannelId;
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
    /// The other channel drawn over this effect's spectrum. Not saved; shared with the app,
    /// which owns the taps.
    comparison: Rc<Cell<Option<ChannelId>>>,
    /// Counts selections, so a job started for an earlier one is not shown.
    selection: u64,
    reference: Vec<f32>,
    masking: u32,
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
        self.stop_if_unused();
    }

    pub(crate) fn comparison(&self) -> Option<ChannelId> {
        self.comparison.get()
    }

    /// The caller redraws the view, which also moves the channel tap.
    pub(super) fn compare(&mut self, channel: Option<ChannelId>) {
        if self.comparison.replace(channel) == channel {
            return;
        }
        self.selection += 1;
        self.reference.clear();
        self.masking = 0;
        self.stop_if_unused();
    }

    pub(super) fn shared_comparison(&self) -> Rc<Cell<Option<ChannelId>>> {
        Rc::clone(&self.comparison)
    }

    /// Levels of the compared channel; empty when there is nothing to draw.
    pub(crate) fn reference(&self) -> &[f32] {
        if self.comparison.get().is_some() {
            &self.reference
        } else {
            &[]
        }
    }

    /// Third octaves where this effect's output and the compared channel may mask each other,
    /// as [`possible_masking`] reports them.
    pub(crate) fn masking(&self) -> u32 {
        if self.comparison.get().is_some() {
            self.masking
        } else {
            0
        }
    }

    fn stop_if_unused(&mut self) {
        if self.mode == SpectrumMode::Off && self.comparison.get().is_none() {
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
        // With the mode off the output is still analyzed for a comparison.
        if self.mode == SpectrumMode::Off {
            &[]
        } else {
            &self.output
        }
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
        self.reference.clear();
        self.masking = 0;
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
    reference: Option<Reference>,
    masking: u32,
}

/// The compared channel's analysis, started afresh for every selection.
struct Reference {
    selection: u64,
    spectrum: Spectrum,
    levels: Vec<f32>,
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
            reference: None,
            masking: 0,
        }
    }

    /// Without a monitor the input is silence, so the display falls.
    fn run(
        &mut self,
        monitor: Option<&EffectMonitor>,
        reference: Option<&EffectMonitor>,
        selection: Option<u64>,
        elapsed: Duration,
    ) {
        let frames = monitor.map_or(0, |monitor| monitor.input(&mut self.samples));
        let levels = self.input.update(&self.samples[..frames], elapsed);
        self.input_levels.clear();
        self.input_levels.extend_from_slice(levels);
        let frames = monitor.map_or(0, |monitor| monitor.output(&mut self.samples));
        let levels = self.output.update(&self.samples[..frames], elapsed);
        self.output_levels.clear();
        self.output_levels.extend_from_slice(levels);
        let Some(selection) = selection else {
            self.reference = None;
            self.masking = 0;
            return;
        };
        if self
            .reference
            .as_ref()
            .is_none_or(|current| current.selection != selection)
        {
            self.reference = Some(Reference {
                selection,
                spectrum: Spectrum::new(self.rate_hz),
                levels: Vec::new(),
            });
        }
        if let Some(current) = &mut self.reference {
            let frames = reference.map_or(0, |monitor| monitor.output(&mut self.samples));
            let levels = current.spectrum.update(&self.samples[..frames], elapsed);
            current.levels.clear();
            current.levels.extend_from_slice(levels);
            self.masking = possible_masking(&self.output_levels, &current.levels);
        }
    }

    fn silent(&self) -> bool {
        self.input_levels
            .iter()
            .chain(&self.output_levels)
            .chain(
                self.reference
                    .iter()
                    .flat_map(|reference| &reference.levels),
            )
            .all(|&level| level <= FLOOR_DB)
    }
}

impl EffectWindow {
    /// One clock tick. A new analysis starts only after the previous one has finished.
    pub(super) fn update_spectrum(
        &mut self,
        monitor: Option<Arc<EffectMonitor>>,
        reference: Option<Arc<EffectMonitor>>,
        rate_hz: Option<u32>,
        playing: bool,
        now: Instant,
        cx: &mut Context<Self>,
    ) {
        let spectrum = &mut self.spectrum;
        spectrum.monitor = monitor;
        // The app can have dropped the comparison with a deleted channel.
        spectrum.stop_if_unused();
        let Some(rate_hz) = rate_hz else { return };
        // A stopped transport leaves old sound in the monitors, so only a playing one is read.
        let monitor = if playing {
            spectrum.monitor.clone()
        } else {
            None
        };
        let reference = reference.filter(|_| playing);
        let selection = spectrum.comparison.get().map(|_| spectrum.selection);
        if (spectrum.mode == SpectrumMode::Off && selection.is_none())
            || spectrum.job.is_some()
            || (monitor.is_none() && reference.is_none() && !spectrum.falling.get())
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
            analysis.run(monitor.as_deref(), reference.as_deref(), selection, elapsed);
            (analysis, monitor.is_some() || reference.is_some())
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
                    if let Some(reference) = &mut analysis.reference
                        && reference.selection == spectrum.selection
                        && spectrum.comparison.get().is_some()
                    {
                        std::mem::swap(&mut spectrum.reference, &mut reference.levels);
                        spectrum.masking = analysis.masking;
                    }
                }
                spectrum.analysis = Some(analysis);
                cx.notify();
            })
            .ok();
        }));
    }
}
