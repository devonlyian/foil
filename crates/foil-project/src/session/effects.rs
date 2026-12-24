//! The effects Foil processes itself, and what their parameters mean.
//!
//! A built-in effect is a kind of [`PluginKey`]. Its settings are the value of every parameter, in
//! address order, so comparing, restoring and merging treat it like any other insert.

use super::{
    automation::PluginParameter,
    routing::{PluginKey, PluginState},
    *,
};

const EQ_BANDS: u32 = 24;
/// Addresses below this are global. Band `b` starts at `BAND_STRIDE * (b + 1)`.
const BAND_STRIDE: u32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BuiltInEffect {
    Equalizer,
    Compressor,
    Limiter,
    Reverb,
}

/// One parameter of a built-in effect. It exists only for an address its effect has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EffectParameter {
    effect: BuiltInEffect,
    address: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    Linear,
    Logarithmic,
    Stepped,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParameterSpec {
    pub name: &'static str,
    pub unit: &'static str,
    pub minimum: f32,
    pub maximum: f32,
    pub default: f32,
    pub scale: Scale,
    pub automatable: bool,
    /// Whether a change needs the audio graph to be prepared again.
    pub structural: bool,
}

const fn linear(
    name: &'static str,
    unit: &'static str,
    (minimum, maximum): (f32, f32),
    default: f32,
) -> ParameterSpec {
    ParameterSpec {
        name,
        unit,
        minimum,
        maximum,
        default,
        scale: Scale::Linear,
        automatable: true,
        structural: false,
    }
}

const fn logarithmic(
    name: &'static str,
    unit: &'static str,
    range: (f32, f32),
    default: f32,
) -> ParameterSpec {
    ParameterSpec {
        scale: Scale::Logarithmic,
        ..linear(name, unit, range, default)
    }
}

/// A choice among `0..=maximum`, starting at the first.
const fn choice(name: &'static str, maximum: f32) -> ParameterSpec {
    ParameterSpec {
        scale: Scale::Stepped,
        automatable: false,
        ..linear(name, "", (0., maximum), 0.)
    }
}

// Addresses are stored in projects: append to these tables, never reorder them.
const EQ_GLOBAL: &[ParameterSpec] = &[
    linear("Output gain", "dB", (-24., 24.), 0.),
    ParameterSpec {
        structural: true,
        ..choice("Phase", 1.)
    },
];
const EQ_BAND: &[ParameterSpec] = &[
    // 0 is no band, 1 an enabled one, 2 a disabled one.
    choice("State", 2.),
    // Bell, low shelf, high shelf, low cut, high cut, notch, band pass, tilt.
    choice("Shape", 7.),
    logarithmic("Frequency", "Hz", (10., 30_000.), 1_000.),
    linear("Gain", "dB", (-30., 30.), 0.),
    logarithmic("Q", "", (0.025, 40.), 1.),
    // 12, 24, 36, 48, 72 and 96 dB per octave.
    choice("Slope", 5.),
    // Stereo, left, right, mid, side.
    choice("Placement", 4.),
    // Zero keeps the band static. Only bells and shelves move.
    linear("Dynamic range", "dB", (-30., 30.), 0.),
    linear("Threshold", "dB", (-80., 0.), -30.),
    logarithmic("Attack", "ms", (0.1, 500.), 10.),
    logarithmic("Release", "ms", (5., 5_000.), 100.),
];
const COMPRESSOR: &[ParameterSpec] = &[
    linear("Threshold", "dB", (-60., 0.), -18.),
    logarithmic("Ratio", "", (1., 20.), 3.),
    logarithmic("Attack", "ms", (0.05, 200.), 10.),
    logarithmic("Release", "ms", (5., 3_000.), 120.),
    linear("Knee", "dB", (0., 24.), 6.),
    linear("Makeup", "dB", (-12., 24.), 0.),
    linear("Mix", "%", (0., 100.), 100.),
    // The minimum leaves the detector unfiltered.
    logarithmic("Detector low cut", "Hz", (20., 500.), 20.),
];
const LIMITER: &[ParameterSpec] = &[
    linear("Gain", "dB", (0., 24.), 0.),
    linear("Ceiling", "dBTP", (-24., 0.), -1.),
    logarithmic("Release", "ms", (10., 1_000.), 100.),
    // 0 is Standard (8x), 1 High Quality (16x), which projects saved without it also get.
    ParameterSpec {
        default: 1.,
        ..choice("Quality", 1.)
    },
];
const REVERB: &[ParameterSpec] = &[
    linear("Size", "%", (0., 100.), 50.),
    logarithmic("Decay", "s", (0.1, 20.), 2.),
    linear("Pre-delay", "ms", (0., 250.), 20.),
    logarithmic("Damping", "Hz", (1_000., 20_000.), 6_000.),
    logarithmic("Low cut", "Hz", (20., 1_000.), 100.),
    logarithmic("High cut", "Hz", (1_000., 20_000.), 12_000.),
    linear("Width", "%", (0., 100.), 100.),
    linear("Mix", "%", (0., 100.), 100.),
];
const REVERB_MIX: u64 = 7;
/// The first mix of a spatial effect that the direct sound also passes through.
const INSERT_MIX: f32 = 25.;

impl BuiltInEffect {
    pub const ALL: &[Self] = &[
        Self::Equalizer,
        Self::Compressor,
        Self::Limiter,
        Self::Reverb,
    ];

    /// Stored in projects, so it never changes.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Equalizer => "equalizer",
            Self::Compressor => "compressor",
            Self::Limiter => "limiter",
            Self::Reverb => "reverb",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|effect| effect.id() == id)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Equalizer => "EQ",
            Self::Compressor => "Compressor",
            Self::Limiter => "Limiter",
            Self::Reverb => "Reverb",
        }
    }

    /// The parameters outside any band.
    const fn globals(self) -> &'static [ParameterSpec] {
        match self {
            Self::Equalizer => EQ_GLOBAL,
            Self::Compressor => COMPRESSOR,
            Self::Limiter => LIMITER,
            Self::Reverb => REVERB,
        }
    }

    /// Every parameter, in address order.
    pub fn parameters(self) -> impl Iterator<Item = EffectParameter> + Clone {
        let global = self.globals().len() as u32;
        let band = EQ_BAND.len() as u32;
        let bands = if self == Self::Equalizer { EQ_BANDS } else { 0 };
        (0..global)
            .chain(
                (1..=bands)
                    .flat_map(move |number| (0..band).map(move |item| BAND_STRIDE * number + item)),
            )
            .map(move |address| EffectParameter {
                effect: self,
                address,
            })
    }

    pub fn parameter(self, address: u64) -> Option<EffectParameter> {
        let address = u32::try_from(address).ok()?;
        let exists = match self {
            Self::Equalizer => {
                let (band, item) = (address / BAND_STRIDE, (address % BAND_STRIDE) as usize);
                match band {
                    0 => item < EQ_GLOBAL.len(),
                    _ => band <= EQ_BANDS && item < EQ_BAND.len(),
                }
            }
            _ => (address as usize) < self.globals().len(),
        };
        exists.then_some(EffectParameter {
            effect: self,
            address,
        })
    }

    /// A new device's settings: every parameter at its default.
    pub fn unit(self) -> PluginState {
        let own = self
            .parameters()
            .map(|parameter| (parameter.address(), f64::from(parameter.spec().default)))
            .collect();
        PluginState::new(PluginKey::BuiltIn(self), self.name(), Arc::default()).with_own(own)
    }

    /// [`Self::unit`], as first inserted on `channel`. Only a return leaves the direct sound to
    /// the channels that feed it, so a reverb anywhere else starts mostly dry.
    pub fn unit_on(self, channel: ChannelId) -> PluginState {
        let mut unit = self.unit();
        let mix = match self {
            Self::Reverb => self.parameter(REVERB_MIX),
            Self::Equalizer | Self::Compressor | Self::Limiter => None,
        };
        if let Some(mix) = mix.filter(|_| !matches!(channel, ChannelId::Fx(_))) {
            unit.set_setting(mix, INSERT_MIX);
        }
        unit
    }
}

impl EffectParameter {
    pub const fn effect(self) -> BuiltInEffect {
        self.effect
    }

    pub const fn address(self) -> u64 {
        self.address as u64
    }

    /// Its place among the globals or in its band.
    const fn item(self) -> usize {
        match self.effect {
            BuiltInEffect::Equalizer => (self.address % BAND_STRIDE) as usize,
            _ => self.address as usize,
        }
    }

    /// Where the value sits in [`PluginState::own`].
    pub fn index(self) -> usize {
        match self.band() {
            Some(band) => EQ_GLOBAL.len() + band * EQ_BAND.len() + self.item(),
            None => self.item(),
        }
    }

    pub fn spec(self) -> ParameterSpec {
        match self.band() {
            Some(_) => EQ_BAND[self.item()],
            None => self.effect.globals()[self.item()],
        }
    }

    /// The band this parameter belongs to, counted from 0.
    pub fn band(self) -> Option<usize> {
        match self.effect {
            BuiltInEffect::Equalizer => (self.address / BAND_STRIDE)
                .checked_sub(1)
                .map(|band| band as usize),
            _ => None,
        }
    }

    pub fn accepts(self, value: f32) -> bool {
        let spec = self.spec();
        // A range never contains NaN or an infinity.
        (spec.minimum..=spec.maximum).contains(&value)
            && (spec.scale != Scale::Stepped || value.fract() == 0.)
    }

    /// The nearest value an edit stores: four significant digits on a logarithmic scale, tenths on
    /// a linear one and whole numbers for a choice.
    pub fn quantize(self, value: f32) -> f32 {
        let spec = self.spec();
        let value = f64::from(value);
        let value = match spec.scale {
            Scale::Linear => (value * 10.).round() / 10.,
            Scale::Stepped => value.round(),
            Scale::Logarithmic if value > 0. => {
                let step = 10_f64.powi(value.log10().floor() as i32 - 3);
                (value / step).round() * step
            }
            Scale::Logarithmic => f64::from(spec.minimum),
        };
        (value as f32).clamp(spec.minimum, spec.maximum)
    }

    /// How a curve of this parameter reads.
    pub fn description(self) -> Result<PluginParameter, EditError> {
        let spec = self.spec();
        let name: Arc<str> = match self.band() {
            // "Q" is a symbol and keeps its case.
            Some(band) if spec.name.len() == 1 => format!("Band {} {}", band + 1, spec.name).into(),
            Some(band) => format!("Band {} {}", band + 1, spec.name.to_ascii_lowercase()).into(),
            None => spec.name.into(),
        };
        let parameter = PluginParameter::new(
            name,
            spec.unit,
            f64::from(spec.minimum)..f64::from(spec.maximum),
            spec.scale == Scale::Stepped,
        )?;
        if spec.scale == Scale::Logarithmic {
            parameter.logarithmic()
        } else {
            Ok(parameter)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::routing::{RoutingEdit, RoutingOp},
        *,
    };

    fn route(session: &mut Session, operation: RoutingOp) -> Result<(), EditError> {
        session.execute(Command::Routing(RoutingEdit::new(session, operation)))
    }

    #[test]
    fn a_reverb_starts_mostly_dry_except_on_a_return() {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let track = session.channels()[0].id();
        let mix = BuiltInEffect::Reverb.parameter(REVERB_MIX).unwrap();
        assert_eq!(mix.spec().name, "Mix");
        let id = uuid::Uuid::from_u128(1);
        for (channel, expected) in [
            (track, 25.),
            (ChannelId::Group(id), 25.),
            (ChannelId::Master, 25.),
            (ChannelId::Fx(id), 100.),
        ] {
            let unit = BuiltInEffect::Reverb.unit_on(channel);
            assert_eq!(unit.setting(mix), Some(expected), "{channel:?}");
        }
        assert_eq!(
            BuiltInEffect::Compressor.unit_on(track),
            BuiltInEffect::Compressor.unit()
        );
    }

    #[test]
    fn logarithmic_curves_round_trip_across_their_range() {
        let frequency = BuiltInEffect::Equalizer.parameter(34).unwrap();
        let description = frequency.description().unwrap();
        for plain in [10., 100., 1_000., 12_345., 30_000.] {
            let back = description.plain(description.normalized(plain));
            assert!((back / plain - 1.).abs() < 1e-5, "{plain} became {back}");
        }
        let middle = description.plain(0.5);
        assert!((middle - (10_f64 * 30_000.).sqrt()).abs() < 1e-6);
    }

    #[test]
    fn routing_takes_only_complete_in_range_built_in_settings() {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let channel = session.channels()[0].id();
        let unit = BuiltInEffect::Equalizer.unit();
        let insert = |unit| RoutingOp::Insert {
            channel,
            index: 0,
            unit,
        };

        let mut short = unit.own().to_vec();
        short.pop();
        let mut outside = unit.own().to_vec();
        outside[0].1 = 25.;
        let mut between_choices = unit.own().to_vec();
        between_choices[1].1 = 0.5;
        for own in [short, outside, between_choices] {
            assert_eq!(
                route(&mut session, insert(unit.clone().with_own(own.into()))),
                Err(EditError::InvalidPlugin)
            );
        }
        let opaque = PluginState::new(unit.key().clone(), "EQ", Arc::from([1]))
            .with_own(Arc::clone(unit.own()));
        assert_eq!(
            route(&mut session, insert(opaque)),
            Err(EditError::InvalidPlugin)
        );

        route(&mut session, insert(unit.clone())).unwrap();
        let device = session.channel(channel).unwrap().inserts()[0];
        let replaced = RoutingOp::State {
            channel,
            device,
            state: Arc::default(),
            own: Arc::default(),
            version: None,
        };
        assert_eq!(route(&mut session, replaced), Err(EditError::InvalidPlugin));
    }
}
