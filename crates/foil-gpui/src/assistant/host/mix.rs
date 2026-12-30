//! The mix as the model reads it. A channel's ID is its place in the frozen song, so the IDs of
//! groups and returns stay on this computer.

use foil_ai::{
    coordinator::{
        ChannelKind, ChannelReadout, EffectSetting, HostError, MaskedBy, MaskedPassage,
        MaskingReadout, MixAnalysis, MixerBand, MixerChannel, MixerEffect, MixerReadout, MixerSend,
    },
    tools::{AnalyzeMix, ToolCall, ToolId},
};
use foil_audio::{AnalysisJob, AnalysisReport, ExportRange};
use foil_dsp::{
    analysis::{MixMeasurement, OCTAVES_HZ},
    equalizer::BANDS,
    masking::Masking,
};
use foil_project::{
    review::proposal::{EditProposal, EqBandEdit, MixOp},
    session::{
        Channel, ChannelId, DeviceId, Param, Session,
        effects::{BuiltInEffect, eq::EqBand},
    },
};

use super::Base;
use crate::analysis::{MAX_MASKERS, MIN_MASKER_PERCENT};

/// The covered passages to name, the longest first.
const MAX_PASSAGES: usize = 5;

/// What an analysis for the model measures, so that it gives the numbers of the Analysis panel.
#[derive(Clone)]
pub(in crate::assistant) struct MixContext {
    pub(in crate::assistant) range: ExportRange,
    pub(in crate::assistant) rate_hz: u32,
}

/// Rounded to the tenth that Foil shows.
fn tenth(value: f64) -> f64 {
    (value * 10.).round() / 10.
}

fn whole_percent(value: f64) -> u8 {
    value.round() as u8
}

fn position(channels: &[Channel], id: ChannelId) -> Option<ToolId> {
    let place = channels.iter().position(|channel| channel.id() == id)?;
    Some(ToolId(place as u64))
}

const fn kind(channel: &Channel) -> ChannelKind {
    match channel.id() {
        ChannelId::Master | ChannelId::Mastering => ChannelKind::Master,
        ChannelId::Group(_) => ChannelKind::Group,
        ChannelId::Fx(_) | ChannelId::Reverb | ChannelId::Delay => ChannelKind::Return,
        _ => ChannelKind::Audio,
    }
}

fn effect(session: &Session, channel: ChannelId, device: DeviceId) -> MixerEffect {
    let unit = session.plugin_state(device);
    let built_in = unit.and_then(|unit| Some((unit, unit.key().built_in()?)));
    let mut eq_bands = None;
    let mut settings = None;
    match built_in {
        Some((unit, BuiltInEffect::Equalizer)) => {
            let bands = (0..BANDS).filter_map(|band| {
                let EqBand {
                    shape,
                    frequency_hz,
                    gain_db,
                    q,
                } = EqBand::read(unit, band)?;
                Some(MixerBand {
                    band: band as u8 + 1,
                    shape,
                    frequency_hz,
                    gain_db,
                    q,
                })
            });
            eq_bands = Some(bands.collect());
        }
        Some((unit, effect)) => {
            let values = effect.parameters().filter_map(|parameter| {
                let spec = parameter.spec();
                Some(EffectSetting {
                    name: spec.name,
                    value: unit.setting(parameter)?,
                    unit: spec.unit,
                })
            });
            settings = Some(values.collect());
        }
        None => {}
    }
    MixerEffect {
        name: session.device_name(device).unwrap_or_default().into(),
        bypassed: session.bypassed(channel, device),
        eq_bands,
        settings,
    }
}

fn send(session: &Session, source: ChannelId, target: ChannelId) -> Option<MixerSend> {
    let param = Param::Send(source, target);
    let mode = session.send_mode(source, target).unwrap_or_default();
    Some(MixerSend {
        channel_id: position(session.channels(), target)?,
        level_db: session
            .value(param)
            .filter(|&db| mode.enabled && !param.is_silent_send(db)),
        pre_fader: mode.pre_fader,
    })
}

fn mixer_channel(session: &Session, place: usize, channel: &Channel) -> MixerChannel {
    let id = channel.id();
    let automated = [("gain", Param::Gain(id)), ("pan", Param::Pan(id))]
        .into_iter()
        .filter(|&(_, param)| session.envelope(param).is_some_and(|curve| curve.enabled()))
        .map(|(name, _)| name);
    MixerChannel {
        channel_id: ToolId(place as u64),
        name: channel.name().into(),
        kind: if channel.is_instrument() {
            ChannelKind::Instrument
        } else {
            kind(channel)
        },
        output_id: (id != ChannelId::Master)
            .then(|| position(session.channels(), channel.output()))
            .flatten(),
        gain_db: session.value(Param::Gain(id)).unwrap_or(0.),
        pan: session.value(Param::Pan(id)).unwrap_or(0.),
        heard: !session.silenced(id) && !session.send_only(id),
        automated: automated.collect(),
        sends: channel
            .sends()
            .iter()
            .filter_map(|&(target, _)| send(session, id, target))
            .collect(),
        effects: channel
            .inserts()
            .iter()
            .map(|&device| effect(session, id, device))
            .collect(),
    }
}

impl Base {
    fn mix_channel(&self, id: ToolId) -> Result<ChannelId, HostError> {
        usize::try_from(id.0)
            .ok()
            .and_then(|place| self.song().channels().get(place))
            .map(Channel::id)
            .ok_or(HostError::OutsideScope)
    }

    pub(super) fn propose_mix(&self, calls: &[ToolCall]) -> Result<EditProposal, HostError> {
        let Self::Original(base) = self else {
            return Err(HostError::InvalidProposal);
        };
        let operations = calls
            .iter()
            .map(|call| match call {
                ToolCall::SetGain(args) => Ok(MixOp::Level {
                    param: Param::Gain(self.mix_channel(args.channel_id)?),
                    value: args.gain_db,
                }),
                ToolCall::SetPan(args) => Ok(MixOp::Level {
                    param: Param::Pan(self.mix_channel(args.channel_id)?),
                    value: f32::from(args.pan),
                }),
                ToolCall::EditEq(args) => Ok(MixOp::Equalizer {
                    channel: self.mix_channel(args.channel_id)?,
                    bands: args
                        .bands
                        .iter()
                        .map(|input| EqBandEdit {
                            band: usize::from(input.band).checked_sub(1),
                            values: EqBand {
                                shape: input.shape,
                                frequency_hz: input.frequency_hz,
                                gain_db: input.gain_db,
                                q: input.q,
                            },
                        })
                        .collect(),
                }),
                _ => Err(HostError::InvalidProposal),
            })
            .collect::<Result<_, _>>()?;
        base.propose_mix(operations)
            .map_err(|_| HostError::InvalidProposal)
    }

    pub(super) fn mixer(&self) -> MixerReadout {
        let session = self.song().open();
        let channels = session.channels().iter().enumerate();
        MixerReadout {
            channels: channels
                .map(|(place, channel)| mixer_channel(&session, place, channel))
                .collect(),
        }
    }

    pub(super) fn analyze(
        &self,
        mix: &MixContext,
        query: &AnalyzeMix,
        cancelled: &impl Fn() -> bool,
    ) -> Result<MixAnalysis, HostError> {
        let pulses = self.range(query.start_pulse, query.end_pulse)?;
        let tempo = self.song().tempo();
        let at = |pulse| {
            tempo
                .time_at_pulse(pulse)
                .map_err(|_| HostError::OutsideScope)
        };
        // Pulses are coarser than the chosen range, so all of it is measured as it was chosen.
        let range = if pulses == self.scope().request().pulses() {
            mix.range.clone()
        } else {
            ExportRange::Span(at(pulses.start)?..at(pulses.end)?)
        };
        let report = measure(&self.song().open(), &range, mix.rate_hz, cancelled)?;
        let channels = self.song().channels();
        let pulse = |frame| {
            tempo
                .pulse_at(report.time_at(frame))
                .map_err(|_| HostError::Unavailable)
        };
        Ok(MixAnalysis {
            octaves_hz: OCTAVES_HZ,
            channels: report
                .channels
                .iter()
                .map(|channel| {
                    let id = position(channels, channel.id).ok_or(HostError::Unavailable)?;
                    let masking = channel.masking.as_ref();
                    let masking = masking.map(|masking| masking_readout(masking, channels, &pulse));
                    Ok(channel_readout(id, &channel.mix, masking.transpose()?))
                })
                .collect::<Result<_, HostError>>()?,
        })
    }
}

fn measure(
    session: &Session,
    range: &ExportRange,
    rate_hz: u32,
    cancelled: &impl Fn() -> bool,
) -> Result<AnalysisReport, HostError> {
    let unavailable = |_| HostError::Unavailable;
    let job = AnalysisJob::prepare(session, range, rate_hz, false).map_err(unavailable)?;
    let mut run = job.start().map_err(unavailable)?;
    while !run.is_complete() {
        if cancelled() {
            return Err(HostError::Unavailable);
        }
        // One second of audio at a time, so that Stop takes effect soon.
        run = run
            .advance_cancellable(u64::from(rate_hz), cancelled)
            .map_err(unavailable)?;
    }
    run.finish().map_err(unavailable)
}

fn channel_readout(
    channel_id: ToolId,
    mix: &MixMeasurement,
    masking: Option<MaskingReadout>,
) -> ChannelReadout {
    ChannelReadout {
        channel_id,
        integrated_lufs: mix.integrated_lufs.map(tenth),
        short_term_max_lufs: mix.loudest.map(|spot| tenth(spot.value)),
        true_peak_dbtp: mix.true_peak.map(|spot| tenth(spot.value)),
        crest_db: mix.crest_db.map(tenth),
        correlation: mix
            .correlation
            .map(|correlation| (correlation * 100.).round() / 100.),
        width_percent: mix.width_percent.map(whole_percent),
        octaves_db: mix
            .octaves_db
            .map(|octaves| octaves.map(|db| tenth(f64::from(db)))),
        masking,
    }
}

fn masking_readout(
    masking: &Masking<ChannelId>,
    channels: &[Channel],
    pulse: &impl Fn(u64) -> Result<u64, HostError>,
) -> Result<MaskingReadout, HostError> {
    let id = |id| position(channels, id).ok_or(HostError::Unavailable);
    let mut passages: Vec<_> = masking.passages.iter().collect();
    passages.sort_by_key(|passage| std::cmp::Reverse(passage.frames.end - passage.frames.start));
    passages.truncate(MAX_PASSAGES);
    passages.sort_by_key(|passage| passage.frames.start);
    Ok(MaskingReadout {
        masked_percent: masking.percent.map(whole_percent),
        octaves_percent: masking
            .octaves_percent
            .map(|percent| percent.map(|percent| whole_percent(f64::from(percent)))),
        by: masking
            .maskers
            .iter()
            .filter(|(_, share)| *share >= MIN_MASKER_PERCENT)
            .take(MAX_MASKERS)
            .map(|&(masker, share)| {
                Ok(MaskedBy {
                    channel_id: id(masker)?,
                    percent: whole_percent(share),
                })
            })
            .collect::<Result<_, HostError>>()?,
        passages: passages
            .into_iter()
            .map(|passage| {
                Ok(MaskedPassage {
                    start_pulse: pulse(passage.frames.start)?,
                    end_pulse: pulse(passage.frames.end)?,
                    channel_id: id(passage.masker)?,
                })
            })
            .collect::<Result<_, HostError>>()?,
    })
}
