//! Which engine corrects a song's vocal, and how scene settings map onto the parameters an
//! external plug-in exposes.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::super::{LiveError, RackSlot, Scene, SlotId};
use super::{PitchRange, PitchScale, PitchSettings, ResolvedScale, ScaleKind, VibratoShape};

/// Positions in the values of a [`PitchControl::Scale`] binding.
const MAJOR: usize = 0;
const NATURAL_MINOR: usize = 1;
const HARMONIC_MINOR: usize = 2;
const MELODIC_MINOR: usize = 3;
const CHROMATIC: usize = 4;

/// How far, in steps, a value may be from the step grid.
const STEP_TOLERANCE: f64 = 1e-6;

/// One setting an external parameter can stand for. Turning the correction on and off is not one:
/// that is the slot's wet switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PitchControl {
    Range,
    Tracking,
    ReferenceTenthsHz,
    RetuneMs,
    Amount,
    Flex,
    Humanize,
    PreserveFormants,
    ThroatPercent,
    NaturalVibrato,
    IgnoreVibrato,
    VibratoShape,
    VibratoRateTenthsHz,
    VibratoDelayMs,
    VibratoOnsetMs,
    VibratoVariation,
    VibratoPitchCents,
    VibratoAmplitudePercent,
    VibratoFormantPercent,
    Root,
    Scale,
    // The notes are sounding pitches, counted from C.
    #[serde(rename = "note_0")]
    Note0,
    #[serde(rename = "note_1")]
    Note1,
    #[serde(rename = "note_2")]
    Note2,
    #[serde(rename = "note_3")]
    Note3,
    #[serde(rename = "note_4")]
    Note4,
    #[serde(rename = "note_5")]
    Note5,
    #[serde(rename = "note_6")]
    Note6,
    #[serde(rename = "note_7")]
    Note7,
    #[serde(rename = "note_8")]
    Note8,
    #[serde(rename = "note_9")]
    Note9,
    #[serde(rename = "note_10")]
    Note10,
    #[serde(rename = "note_11")]
    Note11,
}

impl PitchControl {
    /// Every control, keys and scales before the notes.
    pub const ALL: [Self; 33] = [
        Self::Range,
        Self::Tracking,
        Self::ReferenceTenthsHz,
        Self::RetuneMs,
        Self::Amount,
        Self::Flex,
        Self::Humanize,
        Self::PreserveFormants,
        Self::ThroatPercent,
        Self::NaturalVibrato,
        Self::IgnoreVibrato,
        Self::VibratoShape,
        Self::VibratoRateTenthsHz,
        Self::VibratoDelayMs,
        Self::VibratoOnsetMs,
        Self::VibratoVariation,
        Self::VibratoPitchCents,
        Self::VibratoAmplitudePercent,
        Self::VibratoFormantPercent,
        Self::Root,
        Self::Scale,
        Self::Note0,
        Self::Note1,
        Self::Note2,
        Self::Note3,
        Self::Note4,
        Self::Note5,
        Self::Note6,
        Self::Note7,
        Self::Note8,
        Self::Note9,
        Self::Note10,
        Self::Note11,
    ];

    /// How many values a binding of this control holds:
    ///
    /// - a continuous control: the plug-in values for its lowest and highest setting;
    /// - a switch: off, on;
    /// - range: auto, low, mid, high;
    /// - vibrato shape: off, sine, saw, square;
    /// - root: C to B;
    /// - scale: major, natural, harmonic and melodic minor, chromatic;
    /// - a note: target, removed, bypassed.
    pub const fn value_count(self) -> usize {
        match self {
            Self::Range | Self::VibratoShape => 4,
            Self::Root => 12,
            Self::Scale => 5,
            Self::Note0
            | Self::Note1
            | Self::Note2
            | Self::Note3
            | Self::Note4
            | Self::Note5
            | Self::Note6
            | Self::Note7
            | Self::Note8
            | Self::Note9
            | Self::Note10
            | Self::Note11 => 3,
            _ => 2,
        }
    }

    /// The pitch class of a note control.
    const fn note(self) -> Option<u8> {
        let note = (self as u8).wrapping_sub(Self::Note0 as u8);
        if note < 12 { Some(note) } else { None }
    }
}

/// One control tied to one parameter of the engine's slot, with values as the plug-in takes them.
#[derive(Debug, Clone, PartialEq)]
pub struct PitchBinding {
    control: PitchControl,
    address: u64,
    minimum: f64,
    maximum: f64,
    step: Option<f64>,
    values: Arc<[Option<f64>]>,
}

impl PitchBinding {
    /// `values` holds [`PitchControl::value_count`] distinct values inside the parameter's range
    /// and on its steps. A continuous control may run either way. Only a scale may lack some.
    pub fn new(
        control: PitchControl,
        address: u64,
        minimum: f64,
        maximum: f64,
        step: Option<f64>,
        values: Vec<Option<f64>>,
    ) -> Result<Self, LiveError> {
        if !minimum.is_finite()
            || !maximum.is_finite()
            || minimum >= maximum
            || !(maximum - minimum).is_finite()
            || step.is_some_and(|step| !step.is_finite() || step <= 0.)
            || values.len() != control.value_count()
            || (control != PitchControl::Scale && values.contains(&None))
        {
            return Err(LiveError::InvalidPreset);
        }
        let on_step = |value: f64| {
            step.is_none_or(|step| {
                let steps = (value - minimum) / step;
                (steps - steps.round()).abs() <= STEP_TOLERANCE
            })
        };
        let tolerance = step.map_or(0., |step| step * STEP_TOLERANCE * 2.);
        for (index, value) in values.iter().enumerate() {
            let Some(value) = *value else { continue };
            // A range never contains NaN.
            if !(minimum..=maximum).contains(&value)
                || !on_step(value)
                || values[..index]
                    .iter()
                    .flatten()
                    .any(|earlier| (earlier - value).abs() <= tolerance)
            {
                return Err(LiveError::InvalidPreset);
            }
        }
        Ok(Self {
            control,
            address,
            minimum,
            maximum,
            step,
            values: values.into(),
        })
    }

    pub const fn control(&self) -> PitchControl {
        self.control
    }

    pub const fn address(&self) -> u64 {
        self.address
    }

    pub const fn minimum(&self) -> f64 {
        self.minimum
    }

    pub const fn maximum(&self) -> f64 {
        self.maximum
    }

    pub const fn step(&self) -> Option<f64> {
        self.step
    }

    pub fn values(&self) -> &[Option<f64>] {
        &self.values
    }

    /// What to send the parameter for a scene. `None` sends nothing: the key, scale or note is not
    /// known without `resolved`, or the plug-in has no such scale.
    pub fn value(&self, settings: &PitchSettings, resolved: Option<ResolvedScale>) -> Option<f64> {
        let vibrato = &settings.vibrato;
        let index = match self.control {
            PitchControl::Range => match settings.range {
                PitchRange::Auto => 0,
                PitchRange::Low => 1,
                PitchRange::Mid => 2,
                PitchRange::High => 3,
            },
            PitchControl::Tracking => return self.between(settings.tracking, 0., 100.),
            PitchControl::ReferenceTenthsHz => {
                return self.between(settings.reference_tenths_hz, 4000., 4800.);
            }
            PitchControl::RetuneMs => return self.between(settings.retune_ms, 0., 400.),
            PitchControl::Amount => return self.between(settings.amount, 0., 100.),
            PitchControl::Flex => return self.between(settings.flex, 0., 100.),
            PitchControl::Humanize => return self.between(settings.humanize, 0., 100.),
            PitchControl::PreserveFormants => usize::from(settings.preserve_formants),
            PitchControl::ThroatPercent => {
                return self.between(settings.throat_percent, 80., 125.);
            }
            PitchControl::NaturalVibrato => {
                return self.between(settings.natural_vibrato, -100., 100.);
            }
            PitchControl::IgnoreVibrato => usize::from(settings.ignore_vibrato),
            PitchControl::VibratoShape => match vibrato.shape {
                VibratoShape::Off => 0,
                VibratoShape::Sine => 1,
                VibratoShape::Saw => 2,
                VibratoShape::Square => 3,
            },
            PitchControl::VibratoRateTenthsHz => {
                return self.between(vibrato.rate_tenths_hz, 10., 120.);
            }
            PitchControl::VibratoDelayMs => return self.between(vibrato.delay_ms, 0., 2000.),
            PitchControl::VibratoOnsetMs => return self.between(vibrato.onset_ms, 0., 2000.),
            PitchControl::VibratoVariation => return self.between(vibrato.variation, 0., 100.),
            PitchControl::VibratoPitchCents => {
                return self.between(vibrato.pitch_cents, 0., 100.);
            }
            PitchControl::VibratoAmplitudePercent => {
                return self.between(vibrato.amplitude_percent, 0., 50.);
            }
            PitchControl::VibratoFormantPercent => {
                return self.between(vibrato.formant_percent, 0., 20.);
            }
            PitchControl::Root => usize::from(resolved?.root),
            PitchControl::Scale => match resolved?.kind {
                Some(kind) => scale_index(kind),
                None => CHROMATIC,
            },
            note => {
                let resolved = resolved?;
                let bit = 1 << note.note()?;
                if resolved.bypass & bit != 0 {
                    2
                } else {
                    usize::from(resolved.targets & bit == 0)
                }
            }
        };
        self.values.get(index).copied().flatten()
    }

    /// A continuous setting from `low..=high` on the two bound values, rounded to a step.
    fn between(&self, setting: impl Into<f64>, low: f64, high: f64) -> Option<f64> {
        let &[Some(start), Some(end)] = &*self.values else {
            return None;
        };
        let value = start + (setting.into() - low) / (high - low) * (end - start);
        let value = match self.step {
            Some(step) => self.minimum + ((value - self.minimum) / step).round() * step,
            None => value,
        };
        Some(value.clamp(self.minimum, self.maximum))
    }
}

const fn scale_index(kind: ScaleKind) -> usize {
    match kind {
        ScaleKind::Major => MAJOR,
        ScaleKind::NaturalMinor => NATURAL_MINOR,
        ScaleKind::HarmonicMinor => HARMONIC_MINOR,
        ScaleKind::MelodicMinor => MELODIC_MINOR,
    }
}

/// What corrects the pitch of one song's vocal.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum PitchEngine {
    /// Nothing, whatever the scenes hold.
    #[default]
    None,
    /// Foil's own stage in front of the inserts.
    BuiltIn,
    /// An external insert of the song, where it sits. Without bindings it is set by hand in its
    /// own window.
    External {
        slot: SlotId,
        bindings: Arc<[PitchBinding]>,
    },
}

impl PitchEngine {
    /// The insert an external engine uses.
    pub const fn slot(&self) -> Option<SlotId> {
        match self {
            Self::External { slot, .. } => Some(*slot),
            Self::None | Self::BuiltIn => None,
        }
    }

    /// Checks the engine against the inserts and scenes of its preset.
    pub fn validate(&self, inserts: &[RackSlot], scenes: &[Scene]) -> Result<(), LiveError> {
        let Self::External { slot, bindings } = self else {
            return Ok(());
        };
        if !inserts
            .iter()
            .any(|insert| insert.id == *slot && insert.is_external())
        {
            return Err(LiveError::InvalidSlot);
        }
        if bindings.len() > PitchControl::ALL.len() {
            return Err(LiveError::InvalidPreset);
        }
        for (index, binding) in bindings.iter().enumerate() {
            if bindings[..index].iter().any(|earlier| {
                earlier.control == binding.control || earlier.address == binding.address
            }) {
                return Err(LiveError::InvalidPreset);
            }
        }
        let key = bound(bindings, PitchControl::Root).is_some();
        if key != bound(bindings, PitchControl::Scale).is_some()
            || (!key && bindings.iter().any(|b| b.control.note().is_some()))
        {
            return Err(LiveError::InvalidPreset);
        }
        scenes
            .iter()
            .try_for_each(|scene| self.validate_scene(scene))
    }

    /// Whether an external engine can carry out a scene: its slot is not also bypassed, a bound
    /// scale has the scene's modes, and edited notes have a key, scale and all twelve notes bound.
    /// Takes an engine that [`Self::validate`] accepts.
    pub fn validate_scene(&self, scene: &Scene) -> Result<(), LiveError> {
        let Self::External { slot, bindings } = self else {
            return Ok(());
        };
        if scene.bypassed.contains(slot) {
            return Err(LiveError::InvalidScene);
        }
        let settings = &scene.pitch;
        let scale = bound(bindings, PitchControl::Scale);
        if let Some(scale) = scale {
            // A song's key may be either, and may change after this is saved.
            let needed: &[usize] = match settings.scale {
                PitchScale::FollowSong => &[MAJOR, NATURAL_MINOR],
                PitchScale::Manual { scale, .. } => &[scale_index(scale)],
                PitchScale::Chromatic => &[CHROMATIC],
            };
            if needed.iter().any(|&index| scale.values[index].is_none()) {
                return Err(LiveError::InvalidScene);
            }
        }
        if settings.include | settings.remove | settings.bypass != 0
            && (scale.is_none()
                || bindings
                    .iter()
                    .filter(|binding| binding.control.note().is_some())
                    .count()
                    != 12)
        {
            return Err(LiveError::InvalidScene);
        }
        Ok(())
    }
}

fn bound(bindings: &[PitchBinding], control: PitchControl) -> Option<&PitchBinding> {
    bindings.iter().find(|binding| binding.control == control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::routing::{PluginKey, PluginState};

    fn external() -> RackSlot {
        let key = PluginKey::Clap {
            id: "tune".into(),
            version: "1".into(),
            instrument: false,
        };
        RackSlot {
            id: SlotId::new(),
            plugin: PluginState::new(key, "Tune", Arc::from([])),
        }
    }

    /// Values 0, 1, 2… over steps of one.
    fn counted(control: PitchControl, address: u64) -> PitchBinding {
        let values = (0..control.value_count()).map(|n| Some(n as f64)).collect();
        PitchBinding::new(control, address, 0., 11., Some(1.), values).unwrap()
    }

    fn engine(slot: SlotId, bindings: Vec<PitchBinding>) -> PitchEngine {
        PitchEngine::External {
            slot,
            bindings: bindings.into(),
        }
    }

    fn settings() -> PitchSettings {
        Scene::new("a").unwrap().pitch
    }

    #[test]
    fn continuous_values_follow_direction_and_steps() {
        let binding = |values: [f64; 2], step| {
            let values = values.map(Some).to_vec();
            PitchBinding::new(PitchControl::Amount, 1, -1., 1., step, values).unwrap()
        };
        let mut settings = settings();
        settings.amount = 85;
        let value = binding([1., -1.], None).value(&settings, None).unwrap();
        assert!((value - -0.7).abs() < 1e-12);
        let stepped = binding([-1., 1.], Some(0.5)).value(&settings, None);
        assert_eq!(stepped, Some(0.5));
    }

    #[test]
    fn enumerations_pick_the_sounding_key_and_note_state() {
        let settings = settings();
        let resolved = ResolvedScale {
            root: 2,
            kind: Some(ScaleKind::NaturalMinor),
            targets: 1 << 2,
            bypass: 1 << 4,
            estimated: false,
        };
        let value = |control| counted(control, 1).value(&settings, Some(resolved));
        assert_eq!(value(PitchControl::Root), Some(2.));
        assert_eq!(value(PitchControl::Scale), Some(1.));
        assert_eq!(value(PitchControl::Note2), Some(0.));
        assert_eq!(value(PitchControl::Note3), Some(1.));
        assert_eq!(value(PitchControl::Note4), Some(2.));
        assert_eq!(counted(PitchControl::Root, 1).value(&settings, None), None);
    }

    #[test]
    fn bindings_outside_the_parameter_are_refused() {
        let new = |control, step, values: &[Option<f64>]| {
            PitchBinding::new(control, 1, 0., 1., step, values.to_vec())
        };
        let amount = PitchControl::Amount;
        assert!(new(amount, None, &[Some(0.), Some(1.)]).is_ok());
        assert!(new(amount, None, &[Some(0.), Some(2.)]).is_err());
        assert!(new(amount, None, &[Some(0.), Some(f64::NAN)]).is_err());
        assert!(new(amount, None, &[Some(1.), Some(1.)]).is_err());
        assert!(new(amount, None, &[Some(0.), None]).is_err());
        assert!(new(amount, None, &[Some(0.)]).is_err());
        assert!(new(amount, Some(0.), &[Some(0.), Some(1.)]).is_err());
        assert!(new(amount, Some(0.4), &[Some(0.), Some(1.)]).is_err());
        assert!(PitchBinding::new(amount, 1, 1., 1., None, vec![Some(1.); 2]).is_err());
    }

    #[test]
    fn an_engine_needs_an_external_slot_and_unambiguous_bindings() {
        let slot = external();
        let id = slot.id;
        let inserts = [slot];
        let check = |id, bindings| engine(id, bindings).validate(&inserts, &[]);
        let root = counted(PitchControl::Root, 1);
        let scale = counted(PitchControl::Scale, 2);
        assert_eq!(check(id, vec![root.clone(), scale.clone()]), Ok(()));
        assert_eq!(check(SlotId::new(), vec![]), Err(LiveError::InvalidSlot));
        assert!(check(id, vec![root]).is_err());
        assert!(check(id, vec![scale]).is_err());
        assert!(check(id, vec![counted(PitchControl::Note0, 3)]).is_err());
        let flex = counted(PitchControl::Flex, 3);
        assert!(check(id, vec![flex.clone(), counted(PitchControl::Flex, 4)]).is_err());
        assert!(check(id, vec![flex, counted(PitchControl::Amount, 3)]).is_err());
    }

    #[test]
    fn a_scene_must_be_one_the_bindings_can_carry_out() {
        let id = SlotId::new();
        let mut scene = Scene::new("a").unwrap();
        let manual = engine(id, vec![]);
        assert_eq!(manual.validate_scene(&scene), Ok(()));
        scene.bypassed.insert(id);
        assert!(manual.validate_scene(&scene).is_err());
        scene.bypassed.clear();

        let mut scale = counted(PitchControl::Scale, 2).values().to_vec();
        scale[NATURAL_MINOR] = None;
        let scale = PitchBinding::new(PitchControl::Scale, 2, 0., 11., Some(1.), scale).unwrap();
        let mut bindings = vec![counted(PitchControl::Root, 1), scale];
        assert!(engine(id, bindings.clone()).validate_scene(&scene).is_err());
        scene.pitch.scale = PitchScale::Chromatic;
        assert_eq!(engine(id, bindings.clone()).validate_scene(&scene), Ok(()));

        scene.pitch.remove = 1 << 1;
        for (address, control) in (10..).zip(PitchControl::ALL) {
            if control.note().is_some() {
                assert!(engine(id, bindings.clone()).validate_scene(&scene).is_err());
                bindings.push(counted(control, address));
            }
        }
        assert_eq!(engine(id, bindings).validate_scene(&scene), Ok(()));
    }
}
