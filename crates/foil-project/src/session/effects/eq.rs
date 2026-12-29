//! How the bands of [`BuiltInEffect::Equalizer`] are addressed, and what their values mean.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{BAND_STRIDE, BuiltInEffect, EQ_BANDS, EffectParameter};
use crate::session::{Param, Session, routing::PluginState};

/// Items of a band, at the same offset from each band's first address.
pub const STATE: u32 = 0;
pub const SHAPE: u32 = 1;
pub const FREQUENCY: u32 = 2;
pub const GAIN: u32 = 3;
pub const Q: u32 = 4;
pub const SLOPE: u32 = 5;
pub const PLACEMENT: u32 = 6;
pub const RANGE: u32 = 7;
pub const THRESHOLD: u32 = 8;
pub const ATTACK: u32 = 9;
pub const RELEASE: u32 = 10;

pub const BANDS: usize = EQ_BANDS as usize;

/// Values of [`STATE`]. Zero is no band.
pub const ENABLED: f32 = 1.;
pub const DISABLED: f32 = 2.;

/// `band` counts from 0. `None` past the last band.
pub fn band_parameter(band: usize, item: u32) -> Option<EffectParameter> {
    let band = u32::try_from(band).ok()?;
    BuiltInEffect::Equalizer.parameter(u64::from(BAND_STRIDE * band.checked_add(1)? + item))
}

/// In the order of the values of [`SHAPE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EqShape {
    Bell,
    LowShelf,
    HighShelf,
    LowCut,
    HighCut,
    Notch,
    BandPass,
    Tilt,
}

impl EqShape {
    const ALL: [Self; 8] = [
        Self::Bell,
        Self::LowShelf,
        Self::HighShelf,
        Self::LowCut,
        Self::HighCut,
        Self::Notch,
        Self::BandPass,
        Self::Tilt,
    ];

    pub const fn value(self) -> f32 {
        self as u8 as f32
    }

    pub fn from_value(value: f32) -> Option<Self> {
        Self::ALL.into_iter().find(|shape| shape.value() == value)
    }

    pub const fn has_gain(self) -> bool {
        matches!(
            self,
            Self::Bell | Self::LowShelf | Self::HighShelf | Self::Tilt
        )
    }
}

/// What a band does to the sound, apart from its slope, placement and dynamics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBand {
    pub shape: EqShape,
    pub frequency_hz: f32,
    pub gain_db: f32,
    pub q: f32,
}

impl EqBand {
    /// `None` unless `unit` is an EQ whose `band`, counted from 0, is enabled.
    pub fn read(unit: &PluginState, band: usize) -> Option<Self> {
        let value = |item| unit.setting(band_parameter(band, item)?);
        if value(STATE) != Some(ENABLED) {
            return None;
        }
        Some(Self {
            shape: EqShape::from_value(value(SHAPE)?)?,
            frequency_hz: value(FREQUENCY)?,
            gain_db: value(GAIN)?,
            q: value(Q)?,
        })
    }

    /// Every item of a new band in this place, so that nothing of an earlier one survives.
    pub fn fresh(self, band: usize) -> Option<Vec<(EffectParameter, f32)>> {
        [
            (STATE, ENABLED),
            (SHAPE, self.shape.value()),
            (FREQUENCY, self.frequency_hz),
            (
                GAIN,
                if self.shape.has_gain() {
                    self.gain_db
                } else {
                    0.
                },
            ),
            (Q, self.q),
            (SLOPE, 0.),
            (PLACEMENT, 0.),
            (RANGE, 0.),
            (THRESHOLD, -30.),
            (ATTACK, 10.),
            (RELEASE, 100.),
        ]
        .into_iter()
        .map(|(item, value)| {
            let parameter = band_parameter(band, item)?;
            Some((parameter, parameter.quantize(value)))
        })
        .collect()
    }
}

/// The bands that neither exist nor have a curve left over from an earlier one, lowest first.
pub fn free_bands(session: &Session, device: Uuid) -> impl Iterator<Item = usize> {
    let curved = session
        .device_curves(device)
        .filter_map(|(address, _)| BuiltInEffect::Equalizer.parameter(address)?.band())
        .fold(0_u32, |bands, band| bands | 1 << band);
    (0..)
        .map_while(|band| Some((band, band_parameter(band, STATE)?)))
        .filter(move |&(band, parameter)| {
            curved & (1 << band) == 0
                && session.value(Param::Effect { device, parameter }) == Some(0.)
        })
        .map(|(band, _)| band)
}
