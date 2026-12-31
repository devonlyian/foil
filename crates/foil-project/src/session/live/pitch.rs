use super::{KeyMode, LiveError, SongKey};
use serde::{Deserialize, Serialize};
mod binding;
pub use binding::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PitchRange {
    Auto,
    Low,
    Mid,
    High,
}
impl PitchRange {
    pub fn hz(self) -> (u16, u16) {
        match self {
            Self::Auto => (65, 1100),
            Self::Low => (65, 350),
            Self::Mid => (100, 700),
            Self::High => (175, 1100),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VibratoShape {
    Off,
    Sine,
    Saw,
    Square,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleKind {
    Major,
    NaturalMinor,
    HarmonicMinor,
    MelodicMinor,
}
impl ScaleKind {
    fn mask(self) -> u16 {
        match self {
            Self::Major => 0xab5,
            Self::NaturalMinor => 0x5ad,
            Self::HarmonicMinor => 0x9ad,
            Self::MelodicMinor => 0xaad,
        }
    }
}
impl From<KeyMode> for ScaleKind {
    fn from(mode: KeyMode) -> Self {
        match mode {
            KeyMode::Major => Self::Major,
            KeyMode::Minor => Self::NaturalMinor,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PitchScale {
    FollowSong,
    Manual { root: u8, scale: ScaleKind },
    Chromatic,
}

// Serde's internally tagged unit variants otherwise discard extra fields.
impl<'de> Deserialize<'de> for PitchScale {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
        enum Entry {
            FollowSong {},
            Manual { root: u8, scale: ScaleKind },
            Chromatic {},
        }
        Ok(match Entry::deserialize(deserializer)? {
            Entry::FollowSong {} => Self::FollowSong,
            Entry::Manual { root, scale } => Self::Manual { root, scale },
            Entry::Chromatic {} => Self::Chromatic,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedScale {
    pub root: u8,
    pub kind: Option<ScaleKind>,
    pub estimated: bool,
    pub targets: u16,
    pub bypass: u16,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vibrato {
    pub shape: VibratoShape,
    pub rate_tenths_hz: u16,
    pub delay_ms: u16,
    pub onset_ms: u16,
    pub variation: u8,
    pub pitch_cents: u8,
    pub amplitude_percent: u8,
    pub formant_percent: u8,
}
impl Default for Vibrato {
    fn default() -> Self {
        Self {
            shape: VibratoShape::Off,
            rate_tenths_hz: 55,
            delay_ms: 350,
            onset_ms: 250,
            variation: 0,
            pitch_cents: 25,
            amplitude_percent: 0,
            formant_percent: 0,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PitchSettings {
    pub enabled: bool,
    pub scale: PitchScale,
    pub include: u16,
    pub remove: u16,
    pub bypass: u16,
    pub range: PitchRange,
    pub tracking: u8,
    pub reference_tenths_hz: u16,
    pub retune_ms: u16,
    pub amount: u8,
    pub flex: u8,
    pub humanize: u8,
    pub preserve_formants: bool,
    pub throat_percent: u8,
    pub natural_vibrato: i8,
    pub ignore_vibrato: bool,
    pub vibrato: Vibrato,
}
impl Default for PitchSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            scale: PitchScale::FollowSong,
            include: 0,
            remove: 0,
            bypass: 0,
            range: PitchRange::Auto,
            tracking: 50,
            reference_tenths_hz: 4400,
            retune_ms: 35,
            amount: 85,
            flex: 25,
            humanize: 35,
            preserve_formants: true,
            throat_percent: 100,
            natural_vibrato: 0,
            ignore_vibrato: true,
            vibrato: Vibrato::default(),
        }
    }
}
impl PitchSettings {
    pub fn sound(&self, hard: bool) -> Self {
        let natural = Self {
            enabled: self.enabled,
            scale: self.scale,
            include: self.include,
            remove: self.remove,
            bypass: self.bypass,
            range: self.range,
            tracking: self.tracking,
            reference_tenths_hz: self.reference_tenths_hz,
            ..Self::default()
        };
        if hard {
            Self {
                retune_ms: 0,
                amount: 100,
                flex: 0,
                humanize: 0,
                ignore_vibrato: false,
                ..natural
            }
        } else {
            natural
        }
    }
    fn targets(&self, kind: Option<ScaleKind>) -> u16 {
        (kind.map_or(0xfff, ScaleKind::mask) | self.include) & !(self.remove | self.bypass) & 0xfff
    }
    pub fn validate(&self) -> Result<(), LiveError> {
        let v = self.vibrato;
        let valid = match self.scale {
            PitchScale::FollowSong => [ScaleKind::Major, ScaleKind::NaturalMinor]
                .into_iter()
                .all(|k| self.targets(Some(k)) != 0),
            PitchScale::Manual { root, scale } => root < 12 && self.targets(Some(scale)) != 0,
            PitchScale::Chromatic => self.targets(None) != 0,
        };
        if valid
            && (self.include | self.remove | self.bypass) <= 0xfff
            && self.include & (self.remove | self.bypass) == 0
            && self.remove & self.bypass == 0
            && self.tracking <= 100
            && (4000..=4800).contains(&self.reference_tenths_hz)
            && self.retune_ms <= 400
            && self.amount <= 100
            && self.flex <= 100
            && self.humanize <= 100
            && (80..=125).contains(&self.throat_percent)
            && self.natural_vibrato.unsigned_abs() <= 100
            && (10..=120).contains(&v.rate_tenths_hz)
            && v.delay_ms <= 2000
            && v.onset_ms <= 2000
            && v.variation <= 100
            && v.pitch_cents <= 100
            && v.amplitude_percent <= 50
            && v.formant_percent <= 20
        {
            Ok(())
        } else {
            Err(LiveError::InvalidScene)
        }
    }
    pub fn resolve(&self, key: Option<SongKey>, semitones: i8) -> Option<ResolvedScale> {
        let (base, kind, estimated) = match self.scale {
            PitchScale::FollowSong => {
                let k = key?;
                (k.root, Some(k.mode.into()), k.estimated)
            }
            PitchScale::Manual { root, scale } => (root, Some(scale), false),
            PitchScale::Chromatic => (0, None, false),
        };
        let root = (i16::from(base) + i16::from(semitones)).rem_euclid(12) as u8;
        let rotate = |mask: u16| ((mask << root) | (mask >> (12 - root))) & 0xfff;
        Some(ResolvedScale {
            root,
            kind,
            estimated,
            targets: rotate(self.targets(kind)),
            bypass: rotate(self.bypass),
        })
    }
}
