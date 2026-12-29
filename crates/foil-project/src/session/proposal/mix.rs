//! Proposals for levels, pans and EQ. The operations are replayed as ordinary commands on an
//! isolated copy, so every rule of a hand-made edit holds for them too.

use super::{
    effects::eq::{self, EqBand, FREQUENCY, GAIN, Q, SHAPE, band_parameter},
    routing::RoutingDelta,
    validate::{Built, Delta, Draft, MAX_OPERATIONS, Owners, permission},
    *,
};

#[derive(Debug, Clone, PartialEq)]
pub enum MixOp {
    /// Only [`Param::Gain`] or [`Param::Pan`].
    Level { param: Param, value: f32 },
    /// Changes the first Foil EQ of the channel that is not bypassed, or adds one.
    Equalizer {
        channel: ChannelId,
        bands: Vec<EqBandEdit>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBandEdit {
    /// Counted from 0. `None` adds a band.
    pub band: Option<usize>,
    pub values: EqBand,
}

/// One value that a group changes.
#[derive(Debug, Clone, PartialEq)]
pub enum MixEdit {
    Level {
        param: Param,
        before: f32,
        after: f32,
    },
    EqBand {
        channel: ChannelId,
        device: Uuid,
        /// Counted from 0.
        band: usize,
        /// `None` if the band is new.
        before: Option<EqBand>,
        after: EqBand,
    },
}

fn level_channel(param: Param) -> Result<ChannelId, EditError> {
    match param {
        Param::Gain(channel) | Param::Pan(channel) => Ok(channel),
        _ => Err(EditError::Invalid),
    }
}

fn check_channel<'a>(
    session: &'a Session,
    scope: &EditScope,
    id: ChannelId,
) -> Result<&'a Channel, EditError> {
    if scope.locked_tracks.contains(&id) {
        return Err(EditError::ProposalLocked);
    }
    session
        .channels()
        .iter()
        .find(|channel| channel.id() == id)
        .ok_or(EditError::RoutingChannel(id))
}

/// The values as an edit stores them. Rounding moves a value into its range, so one outside is
/// refused first.
fn stored(values: EqBand) -> Result<EqBand, EditError> {
    let item = |item, value| {
        band_parameter(0, item)
            .filter(|parameter| parameter.accepts(value))
            .map(|parameter| parameter.quantize(value))
            .ok_or(EditError::Invalid)
    };
    Ok(EqBand {
        shape: values.shape,
        frequency_hz: item(FREQUENCY, values.frequency_hz)?,
        gain_db: if values.shape.has_gain() {
            item(GAIN, values.gain_db)?
        } else {
            0.
        },
        q: item(Q, values.q)?,
    })
}

/// Each level or pan is a group of its own, and so is the EQ of each channel. One operation that
/// cannot be done refuses them all.
pub(super) fn group(
    session: &Session,
    scope: &EditScope,
    ops: Vec<MixOp>,
) -> Result<Vec<Draft>, EditError> {
    if ops.len() > MAX_OPERATIONS {
        return Err(EditError::Invalid);
    }
    let mut levels = BTreeSet::new();
    let mut equalizers = BTreeSet::new();
    ops.into_iter()
        .map(|op| match op {
            MixOp::Level { param, value } => {
                permission(scope, ProposalOperation::SetLevel)?;
                check_channel(session, scope, level_channel(param)?)?;
                if !param.accepts(value) || !levels.insert(param) {
                    return Err(EditError::Invalid);
                }
                // Faders store tenths. A pan is whole already.
                let value = ((f64::from(value) * 10.).round() / 10.) as f32;
                Ok(Draft::Level { param, value })
            }
            MixOp::Equalizer { channel, bands } => {
                permission(scope, ProposalOperation::EditEqualizer)?;
                let row = check_channel(session, scope, channel)?;
                if bands.is_empty() || !equalizers.insert(channel) {
                    return Err(EditError::Invalid);
                }
                if session.is_frozen(channel) {
                    return Err(EditError::FrozenTrack(channel));
                }
                equalizer(session, row, bands)
            }
        })
        .collect()
}

/// Chooses the device and the place of every band once, so that the preview, the approval and a
/// later comparison mean the same ones.
fn equalizer(
    session: &Session,
    channel: &Channel,
    bands: Vec<EqBandEdit>,
) -> Result<Draft, EditError> {
    let existing = channel.inserts().iter().find_map(|&device| {
        let DeviceId::Plugin(id) = device else {
            return None;
        };
        let unit = session.plugin_state(device)?;
        (unit.key().built_in() == Some(BuiltInEffect::Equalizer)
            && !session.bypassed(channel.id(), device))
        .then_some((id, unit))
    });
    let mut free = match existing {
        Some((device, _)) => eq::free_bands(session, device).collect(),
        None => Vec::from_iter((0..).take_while(|&band| band_parameter(band, SHAPE).is_some())),
    }
    .into_iter();
    let mut named = BTreeSet::new();
    let bands = bands
        .into_iter()
        .map(|edit| {
            let place = match edit.band {
                Some(band) => {
                    let enabled =
                        existing.is_some_and(|(_, unit)| EqBand::read(unit, band).is_some());
                    (enabled && named.insert(band)).then_some(band)
                }
                None => free.next(),
            };
            let values = stored(edit.values)?;
            Ok((
                place.ok_or(EditError::Invalid)?,
                EqBandEdit { values, ..edit },
            ))
        })
        .collect::<Result<_, EditError>>()?;
    Ok(Draft::Equalizer {
        channel: channel.id(),
        device: existing.map_or_else(
            || routing::next_id(&session.channels, &session.mix),
            |(device, _)| device,
        ),
        inserted: existing.is_none(),
        bands,
    })
}

pub(super) fn build(
    session: &Session,
    scope: &EditScope,
    groups: &[(GroupId, &Draft)],
) -> Result<Built, EditError> {
    let mut candidate = session.song_snapshot().open();
    let mut owners = Owners::default();
    for &(group, draft) in groups {
        match draft {
            Draft::Level { param, value } => {
                permission(scope, ProposalOperation::SetLevel)?;
                check_channel(&candidate, scope, level_channel(*param)?)?;
                candidate.execute(Command::Set(*param, *value))?;
                owners.levels.insert(*param, group);
            }
            Draft::Equalizer {
                channel,
                device,
                inserted,
                bands,
            } => {
                permission(scope, ProposalOperation::EditEqualizer)?;
                check_channel(&candidate, scope, *channel)?;
                let edit = if *inserted {
                    let delta = insert(&candidate, *channel, *device, bands)?;
                    candidate.push_edit(Edit::Routing(Arc::new(delta)))
                } else {
                    let values = changed(&candidate, *device, bands)?;
                    let device = DeviceId::Plugin(*device);
                    candidate.execute(Command::SetEffect { device, values })
                };
                edit?;
                owners.equalizers.insert(*channel, group);
            }
            Draft::Instrument { .. } | Draft::Clip { .. } | Draft::Patch { .. } => {
                return Err(EditError::Invalid);
            }
        }
    }
    Ok(Built {
        delta: Delta::Mix(candidate.history().past().into()),
        owners,
    })
}

/// A new EQ goes before the limiter, which has to stay the last to hold the peaks.
fn insert(
    session: &Session,
    channel: ChannelId,
    device: Uuid,
    bands: &[(usize, EqBandEdit)],
) -> Result<RoutingDelta, EditError> {
    let mut unit = BuiltInEffect::Equalizer.unit();
    for (band, edit) in bands {
        for (parameter, value) in edit.values.fresh(*band).ok_or(EditError::Invalid)? {
            unit.set_setting(parameter, value);
        }
    }
    let inserts = session
        .channel(channel)
        .ok_or(EditError::RoutingChannel(channel))?
        .inserts();
    let is_limiter = |&device: &DeviceId| {
        session
            .plugin_state(device)
            .is_some_and(|unit| unit.key().built_in() == Some(BuiltInEffect::Limiter))
    };
    let index = inserts.iter().position(is_limiter).unwrap_or(inserts.len());
    session.prepare_insert(channel, index, unit, device)
}

/// Only what differs, so that automation of a value that stays does not stand in the way.
fn changed(
    session: &Session,
    device: Uuid,
    bands: &[(usize, EqBandEdit)],
) -> Result<Vec<(EffectParameter, f32)>, EditError> {
    let mut values = Vec::new();
    for &(
        band,
        EqBandEdit {
            band: named,
            values: to,
        },
    ) in bands
    {
        if named.is_none() {
            values.extend(to.fresh(band).ok_or(EditError::Invalid)?);
            continue;
        }
        let gain = to.shape.has_gain().then_some((GAIN, to.gain_db));
        for (item, value) in [
            (SHAPE, to.shape.value()),
            (FREQUENCY, to.frequency_hz),
            (Q, to.q),
        ]
        .into_iter()
        .chain(gain)
        {
            let parameter = band_parameter(band, item).ok_or(EditError::Invalid)?;
            values.push((parameter, value));
        }
    }
    values.retain(|&(parameter, value)| {
        session.value(Param::Effect { device, parameter }) != Some(value)
    });
    Ok(values)
}

/// What `draft` changes between the two songs. Empty for MIDI.
pub(super) fn edits(before: &SongSnapshot, after: &Session, draft: &Draft) -> Arc<[MixEdit]> {
    match draft {
        Draft::Level { param, .. } => before
            .value(*param)
            .zip(after.value(*param))
            .filter(|(before, after)| before != after)
            .map(|(before, after)| MixEdit::Level {
                param: *param,
                before,
                after,
            })
            .into_iter()
            .collect(),
        Draft::Equalizer {
            channel,
            device,
            bands,
            ..
        } => {
            let id = DeviceId::Plugin(*device);
            bands
                .iter()
                .filter_map(|&(band, _)| {
                    let old = before
                        .plugin_state(id)
                        .and_then(|unit| EqBand::read(unit, band));
                    let new = EqBand::read(after.plugin_state(id)?, band)?;
                    (old != Some(new)).then_some(MixEdit::EqBand {
                        channel: *channel,
                        device: *device,
                        band,
                        before: old,
                        after: new,
                    })
                })
                .collect()
        }
        Draft::Instrument { .. } | Draft::Clip { .. } | Draft::Patch { .. } => Arc::default(),
    }
}

impl Draft {
    pub(super) const fn is_mix(&self) -> bool {
        matches!(self, Self::Level { .. } | Self::Equalizer { .. })
    }

    /// Whether an edit made in the meantime touches what this group of the mix changes. `None`
    /// for MIDI.
    pub(super) fn mix_conflict(&self, key: MusicChangeKey) -> Option<bool> {
        use ChannelProperty as P;
        let property = |channel| match key {
            MusicChangeKey::Channel(id, property) if id == channel => Some(property),
            _ => None,
        };
        match self {
            Self::Level { param, .. } => Some(
                level_channel(*param).ok().and_then(property).is_some_and(
                    |property| match property {
                        P::Presence => true,
                        P::Value(other) | P::Automation(other) => other == *param,
                        _ => false,
                    },
                ),
            ),
            Self::Equalizer {
                channel, device, ..
            } => Some(property(*channel).is_some_and(|property| match property {
                P::Presence | P::Inserts | P::InsertOrder(_) | P::InsertBypass(_) | P::Frozen => {
                    true
                }
                P::InsertState(other) => other == DeviceId::Plugin(*device),
                P::Automation(Param::Plugin { device: other, .. }) => other == *device,
                _ => false,
            })),
            Self::Instrument { .. } | Self::Clip { .. } | Self::Patch { .. } => None,
        }
    }
}
