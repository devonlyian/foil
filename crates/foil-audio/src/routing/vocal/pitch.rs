//! The pitch correction of a vocal rack: the only place where scene settings become DSP controls
//! and wet switches.

use foil_dsp::pitch::{Controls, PitchCorrector, Vibrato, VibratoShape};
use foil_project::session::live::{
    LiveSong, PitchBinding, PitchControl, PitchEngine, PitchSettings, ResolvedScale, SlotId,
    SongKey, VibratoShape as SavedShape, VocalPreset,
};

use super::{PitchBatch, VocalError};
use crate::{
    live::{PitchReading, PitchStatus},
    plugin::ParameterInfo,
};

/// What fixes the sounding key of one prepared song.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Tuning {
    /// The key of the original recording.
    pub(super) key: Option<SongKey>,
    pub(super) semitones: i8,
}

impl From<&LiveSong> for Tuning {
    fn from(song: &LiveSong) -> Self {
        Self {
            key: song.media().analysis().key,
            semitones: song.semitones(),
        }
    }
}

/// Whether the engine can carry out the last settings.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Bypassed,
    NoKey,
    Unsupported,
    Active,
}

enum Engine {
    Off,
    BuiltIn(Box<PitchCorrector>),
    External(Box<MappedPitch>),
}

/// An external insert and what the user connected of it.
struct MappedPitch {
    slot: SlotId,
    /// In sending order: key and scale, the notes, then the rest. Empty when the user sets the
    /// plug-in in its own window.
    bindings: Box<[PitchBinding]>,
    /// The values of the last scene that turned the plug-in on. The slot numbers the revisions.
    batch: PitchBatch,
}

impl MappedPitch {
    fn new(slot: SlotId, bindings: &[PitchBinding]) -> Self {
        let mut bindings: Box<[PitchBinding]> = bindings.into();
        bindings.sort_unstable_by_key(|binding| {
            let control = binding.control();
            let group = match control {
                PitchControl::Root | PitchControl::Scale => 0,
                control if control >= PitchControl::Note0 => 1,
                _ => 2,
            };
            (group, control)
        });
        Self {
            slot,
            bindings,
            batch: PitchBatch::default(),
        }
    }

    fn fill(&mut self, settings: &PitchSettings, resolved: Option<ResolvedScale>) {
        let mut batch = PitchBatch::default();
        for binding in &self.bindings {
            if let Some(value) = binding.value(settings, resolved) {
                batch.values[batch.len] = (binding.address(), value);
                batch.len += 1;
            }
        }
        self.batch = batch;
    }
}

/// Whether the plug-in still has every bound parameter with the range and steps it was connected
/// with, or else the first address that differs. `parameters` are the eligible ones.
pub(super) fn check_mapping(
    bindings: &[PitchBinding],
    parameters: &[ParameterInfo],
) -> Result<(), u64> {
    // Hosts and the saved file may round a bound differently in its last digits.
    let same = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.);
    for binding in bindings {
        let unchanged = parameters.iter().any(|parameter| {
            parameter.address == binding.address()
                && same(parameter.minimum, binding.minimum())
                && same(parameter.maximum, binding.maximum())
                && match (parameter.step, binding.step()) {
                    (Some(now), Some(saved)) => same(now, saved),
                    (now, saved) => now.is_none() && saved.is_none(),
                }
        });
        if !unchanged {
            return Err(binding.address());
        }
    }
    Ok(())
}

pub(super) struct PitchStage {
    engine: Engine,
    tuning: Tuning,
    state: State,
}

impl PitchStage {
    pub fn prepare(preset: &VocalPreset, tuning: Tuning, rate_hz: u32) -> Result<Self, VocalError> {
        let engine = match preset {
            VocalPreset::Talk(_) => Engine::Off,
            VocalPreset::Song(song) => match song.pitch() {
                PitchEngine::None => Engine::Off,
                PitchEngine::BuiltIn => Engine::BuiltIn(Box::new(
                    PitchCorrector::new(rate_hz)
                        .map_err(|error| VocalError::Invalid(error.to_string()))?,
                )),
                PitchEngine::External { slot, bindings } => {
                    Engine::External(Box::new(MappedPitch::new(*slot, bindings)))
                }
            },
        };
        Ok(Self {
            engine,
            tuning,
            state: State::Bypassed,
        })
    }

    /// Frames the built-in stage delays the voice by, whether it corrects or not.
    pub fn latency_frames(&self) -> usize {
        match &self.engine {
            Engine::BuiltIn(corrector) => corrector.latency_frames(),
            Engine::Off | Engine::External(_) => 0,
        }
    }

    pub fn set(&mut self, settings: &PitchSettings, fx: bool) {
        let resolved = settings.resolve(self.tuning.key, self.tuning.semitones);
        let on = fx && settings.enabled;
        self.state = match &mut self.engine {
            Engine::Off => State::Bypassed,
            Engine::BuiltIn(corrector) => {
                let state = match (on, resolved) {
                    (false, _) => State::Bypassed,
                    (true, None) => State::NoKey,
                    (true, Some(_)) => State::Active,
                };
                // Refused controls leave the corrector as it was.
                match corrector.set(controls(settings, resolved, state == State::Active)) {
                    Ok(()) => state,
                    Err(_) => State::Unsupported,
                }
            }
            Engine::External(mapped) => {
                let state = external_state(&mapped.bindings, settings, resolved, on);
                if state == State::Active {
                    mapped.fill(settings, resolved);
                }
                state
            }
        };
    }

    /// The parameters to drive on `slot`; empty unless it is a mapped engine.
    pub fn mapping(&self, slot: SlotId) -> &[PitchBinding] {
        match &self.engine {
            Engine::External(mapped) if mapped.slot == slot => &mapped.bindings,
            _ => &[],
        }
    }

    /// If the engine is `slot`: whether the scene wants it heard, and what to send it then.
    pub fn external(&self, slot: SlotId) -> Option<(bool, &PitchBatch)> {
        match &self.engine {
            Engine::External(mapped) if mapped.slot == slot => {
                Some((self.state == State::Active, &mapped.batch))
            }
            _ => None,
        }
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        if let Engine::BuiltIn(corrector) = &mut self.engine {
            corrector.process(block);
        }
    }

    pub fn reset(&mut self) {
        if let Engine::BuiltIn(corrector) = &mut self.engine {
            corrector.reset();
        }
    }

    pub fn take_non_finite(&mut self) -> u64 {
        match &mut self.engine {
            Engine::BuiltIn(corrector) => corrector.take_non_finite(),
            Engine::Off | Engine::External(_) => 0,
        }
    }

    /// `waiting` is `None` unless a slot is loaded and its host has not stopped, else whether
    /// it is still bypassed until the plug-in answers with its settings.
    pub fn status(&self, waiting: impl FnOnce(SlotId) -> Option<bool>) -> PitchStatus {
        if matches!(self.engine, Engine::Off) {
            return PitchStatus::Off;
        }
        match self.state {
            State::Bypassed => return PitchStatus::Bypassed,
            State::NoKey => return PitchStatus::NoKey,
            State::Unsupported => return PitchStatus::Unavailable,
            State::Active => {}
        }
        match &self.engine {
            Engine::Off => PitchStatus::Off,
            Engine::BuiltIn(corrector) => {
                corrector
                    .reading()
                    .map_or(PitchStatus::Tracking, |reading| {
                        PitchStatus::Correcting(PitchReading {
                            hz: reading.hz,
                            target: reading.target,
                            cents: reading.cents,
                            confidence: reading.confidence,
                            bypassed: reading.bypassed,
                        })
                    })
            }
            Engine::External(mapped) => match waiting(mapped.slot) {
                None => PitchStatus::Unavailable,
                Some(true) => PitchStatus::Bypassed,
                Some(false) if mapped.bindings.is_empty() => PitchStatus::ExternalManual,
                Some(false) => PitchStatus::ExternalMapped,
            },
        }
    }
}

/// An external engine needs the song's key only if Foil sends it one.
fn external_state(
    bindings: &[PitchBinding],
    settings: &PitchSettings,
    resolved: Option<ResolvedScale>,
    on: bool,
) -> State {
    if !on {
        return State::Bypassed;
    }
    let scale = bindings
        .iter()
        .find(|binding| binding.control() == PitchControl::Scale);
    if scale.is_some() && resolved.is_none() {
        return State::NoKey;
    }
    let edited = settings.include | settings.remove | settings.bypass != 0;
    let notes = || {
        bindings
            .iter()
            .filter(|binding| binding.control() >= PitchControl::Note0)
            .count()
    };
    // Manual mode sends nothing, so it has nothing to lack.
    if !bindings.is_empty()
        && (scale.is_some_and(|scale| scale.value(settings, resolved).is_none())
            || (edited && (scale.is_none() || notes() != 12)))
    {
        return State::Unsupported;
    }
    State::Active
}

/// A disabled corrector only delays, and needs no key.
fn controls(settings: &PitchSettings, resolved: Option<ResolvedScale>, enabled: bool) -> Controls {
    let (min_hz, max_hz) = settings.range.hz();
    let vibrato = settings.vibrato;
    let (targets, bypass) = resolved.map_or((0xfff, 0), |scale| (scale.targets, scale.bypass));
    Controls {
        enabled,
        targets,
        bypass,
        min_hz: f64::from(min_hz),
        max_hz: f64::from(max_hz),
        tracking: f64::from(settings.tracking),
        reference_hz: f64::from(settings.reference_tenths_hz) / 10.,
        retune_ms: f64::from(settings.retune_ms),
        amount: f64::from(settings.amount),
        flex: f64::from(settings.flex),
        humanize: f64::from(settings.humanize),
        preserve_formants: settings.preserve_formants,
        throat_percent: f64::from(settings.throat_percent),
        natural_vibrato: f64::from(settings.natural_vibrato),
        ignore_vibrato: settings.ignore_vibrato,
        vibrato: Vibrato {
            shape: match vibrato.shape {
                SavedShape::Off => VibratoShape::Off,
                SavedShape::Sine => VibratoShape::Sine,
                SavedShape::Saw => VibratoShape::Saw,
                SavedShape::Square => VibratoShape::Square,
            },
            rate_hz: f64::from(vibrato.rate_tenths_hz) / 10.,
            delay_ms: f64::from(vibrato.delay_ms),
            onset_ms: f64::from(vibrato.onset_ms),
            variation: f64::from(vibrato.variation),
            pitch_cents: f64::from(vibrato.pitch_cents),
            amplitude_percent: f64::from(vibrato.amplitude_percent),
            formant_percent: f64::from(vibrato.formant_percent),
        },
    }
}
