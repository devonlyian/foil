//! What the mix read tools tell the model. A value that cannot be given is `null`, never left out,
//! so the model sees that it is unknown.

use foil_project::session::effects::eq::EqShape;
use serde::Serialize;

use crate::tools::ToolId;

#[derive(Debug, Serialize)]
pub struct MixerReadout {
    pub channels: Vec<MixerChannel>,
}

#[derive(Debug, Serialize)]
pub struct MixerChannel {
    pub channel_id: ToolId,
    pub name: String,
    pub kind: ChannelKind,
    /// `None` only for Master.
    pub output_id: Option<ToolId>,
    pub gain_db: f32,
    pub pan: f32,
    pub heard: bool,
    /// The values whose automation is on: "gain" and "pan".
    pub automated: Vec<&'static str>,
    pub sends: Vec<MixerSend>,
    pub effects: Vec<MixerEffect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Audio,
    Instrument,
    Group,
    Return,
    Master,
}

#[derive(Debug, Serialize)]
pub struct MixerSend {
    pub channel_id: ToolId,
    /// `None` if the send is off.
    pub level_db: Option<f32>,
    pub pre_fader: bool,
}

#[derive(Debug, Serialize)]
pub struct MixerEffect {
    pub name: String,
    pub bypassed: bool,
    /// Only for Foil EQ.
    pub eq_bands: Option<Vec<MixerBand>>,
    /// Only for Foil's other effects.
    pub settings: Option<Vec<EffectSetting>>,
}

#[derive(Debug, Serialize)]
pub struct MixerBand {
    /// Counted from 1.
    pub band: u8,
    pub shape: EqShape,
    pub frequency_hz: f32,
    pub gain_db: f32,
    pub q: f32,
}

#[derive(Debug, Serialize)]
pub struct EffectSetting {
    pub name: &'static str,
    pub value: f32,
    pub unit: &'static str,
}

#[derive(Debug, Serialize)]
pub struct MixAnalysis {
    /// The middle of each octave below.
    pub octaves_hz: [f32; 10],
    pub channels: Vec<ChannelReadout>,
}

#[derive(Debug, Serialize)]
pub struct ChannelReadout {
    pub channel_id: ToolId,
    pub integrated_lufs: Option<f64>,
    pub short_term_max_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub crest_db: Option<f64>,
    pub correlation: Option<f64>,
    pub width_percent: Option<u8>,
    pub octaves_db: Option<[f64; 10]>,
    /// `None` if nothing else plays into the same output.
    pub masking: Option<MaskingReadout>,
}

#[derive(Debug, Serialize)]
pub struct MaskingReadout {
    pub masked_percent: Option<u8>,
    pub octaves_percent: [Option<u8>; 10],
    pub by: Vec<MaskedBy>,
    pub passages: Vec<MaskedPassage>,
}

#[derive(Debug, Serialize)]
pub struct MaskedBy {
    pub channel_id: ToolId,
    pub percent: u8,
}

#[derive(Debug, Serialize)]
pub struct MaskedPassage {
    pub start_pulse: u64,
    pub end_pulse: u64,
    /// What covers the channel the most there.
    pub channel_id: ToolId,
}
