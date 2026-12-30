use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::*;
use crate::session::effects::MASTERING_LIMITER;
use crate::session::routing::{MAX_FX_RETURNS, MAX_GROUPS, MAX_PLUGIN_STATE_BYTES};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FxWire {
    returns: Vec<ReturnEntry>,
    inserts: Vec<InsertEntry>,
    sends: Vec<SendEntry>,
    // Both are left out when empty, so that the digests of older FX records stay valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<GroupEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    group_sends: Vec<GroupSendEntry>,
    // Left out when absent, for the same reason.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    mastering: Option<MasteringEntry>,
}

/// Its inserts are listed with those of the other channels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MasteringEntry {
    on: bool,
    target_lufs: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum ChannelRef {
    Track(u64),
    Fx(Uuid),
    Group(Uuid),
    Master,
    Mastering,
}

impl ChannelRef {
    pub(in crate::session) fn new(id: ChannelId) -> Self {
        match id {
            ChannelId::Track(id) => Self::Track(id),
            ChannelId::Fx(id) => Self::Fx(id),
            ChannelId::Group(id) => Self::Group(id),
            ChannelId::Master => Self::Master,
            ChannelId::Mastering => Self::Mastering,
            _ => unreachable!("project channel ID"),
        }
    }

    pub fn id(self) -> ChannelId {
        match self {
            Self::Track(id) => ChannelId::Track(id),
            Self::Fx(id) => ChannelId::Fx(id),
            Self::Group(id) => ChannelId::Group(id),
            Self::Master => ChannelId::Master,
            Self::Mastering => ChannelId::Mastering,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReturnEntry {
    id: Uuid,
    name: String,
    gain_db: f32,
    pan: f32,
    muted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    solo: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    solo_unsafe: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    open_in_muted_group: bool,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    output: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupEntry {
    id: Uuid,
    name: String,
    gain_db: f32,
    pan: f32,
    muted: bool,
    solo: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    solo_safe: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    open_in_muted_group: bool,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    output: Option<Uuid>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    gain_automation: Option<EnvelopeEntry>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pan_automation: Option<EnvelopeEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    device_automation: Vec<DeviceEnvelopeEntry>,
}

// Checkpoints are identified by the hash of this JSON, so an Audio Unit keeps its original,
// untagged form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum InsertEntry {
    AudioUnit(UnitInsertEntry),
    Clap(ClapInsertEntry),
    Vst3(Vst3InsertEntry),
    BuiltIn(BuiltInInsertEntry),
}

impl InsertEntry {
    const fn sidechain(&self) -> Option<ChannelRef> {
        match self {
            Self::AudioUnit(entry) => entry.sidechain,
            Self::Clap(entry) => entry.sidechain,
            Self::Vst3(entry) => entry.sidechain,
            Self::BuiltIn(entry) => entry.sidechain,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnitInsertEntry {
    channel: ChannelRef,
    id: Uuid,
    component_type: u32,
    subtype: u32,
    manufacturer: u32,
    name: String,
    version: u32,
    state_base64: EncodedState,
    bypassed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own_values: Vec<(u64, f64)>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    sidechain: Option<ChannelRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClapInsertEntry {
    channel: ChannelRef,
    id: Uuid,
    plugin: String,
    version: String,
    name: String,
    state_base64: EncodedState,
    bypassed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own_values: Vec<(u64, f64)>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    sidechain: Option<ChannelRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Vst3InsertEntry {
    channel: ChannelRef,
    id: Uuid,
    vst3_class: ClassText,
    version: String,
    name: String,
    state_base64: EncodedState,
    bypassed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own_values: Vec<(u64, f64)>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    sidechain: Option<ChannelRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuiltInInsertEntry {
    channel: ChannelRef,
    id: Uuid,
    built_in: String,
    /// Only the settings that differ from their defaults, by ascending address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    values: Vec<(u64, f32)>,
    bypassed: bool,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    sidechain: Option<ChannelRef>,
}

impl BuiltInInsertEntry {
    fn capture(
        channel: ChannelRef,
        id: Uuid,
        effect: BuiltInEffect,
        unit: &PluginState,
        bypassed: bool,
    ) -> Self {
        let values = effect
            .parameters()
            .zip(unit.own().iter())
            .filter_map(|(parameter, &(address, value))| {
                let value = value as f32;
                (value != parameter.spec().default).then_some((address, value))
            })
            .collect();
        Self {
            channel,
            id,
            built_in: effect.id().to_owned(),
            values,
            bypassed,
            sidechain: unit.sidechain().map(ChannelRef::new),
        }
    }

    fn unit(&self) -> Option<PluginState> {
        let effect = BuiltInEffect::from_id(&self.built_in)?;
        let unit = effect.unit();
        let mut own = unit.own().to_vec();
        let mut previous = None;
        for &(address, value) in &self.values {
            let parameter = effect.parameter(address)?;
            if previous.replace(address) >= Some(address) || !parameter.accepts(value) {
                return None;
            }
            own[parameter.index()].1 = f64::from(value);
        }
        Some(unit.with_own(own.into()))
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct EncodedState(Arc<str>);

impl std::fmt::Debug for EncodedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<opaque plug-in state>")
    }
}

impl Serialize for EncodedState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for EncodedState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Cow::<str>::deserialize(deserializer).map(|value| Self(value.as_ref().into()))
    }
}

impl EncodedState {
    pub(super) fn encode(state: &[u8]) -> Self {
        Self(STANDARD.encode(state).into())
    }

    pub(super) fn decode(&self) -> Result<Arc<[u8]>, StorageError> {
        const INVALID_STATE: StorageError = StorageError::Invalid("invalid plug-in state or size");
        if self.0.len() > MAX_PLUGIN_STATE_BYTES.div_ceil(3) * 4 {
            return Err(INVALID_STATE);
        }
        let state = STANDARD
            .decode(self.0.as_bytes())
            .map_err(|_| INVALID_STATE)?;
        if state.len() > MAX_PLUGIN_STATE_BYTES {
            return Err(INVALID_STATE);
        }
        Ok(state.into())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SendEntry {
    source: u64,
    target: Uuid,
    level_db: f32,
    enabled: bool,
    pre_fader: bool,
    pan_locked: bool,
    pan: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSendEntry {
    source: Uuid,
    target: Uuid,
    level_db: f32,
    enabled: bool,
    pre_fader: bool,
    pan_locked: bool,
    pan: f32,
}

impl FxWire {
    pub(super) fn capture(song: &SongSnapshot) -> Option<Self> {
        let mut wire = Self {
            returns: Vec::new(),
            inserts: Vec::new(),
            sends: Vec::new(),
            groups: Vec::new(),
            group_sends: Vec::new(),
            mastering: None,
        };
        let value = |param| song.value(param).expect("stored routing value");
        let send = |source: ChannelId, target: ChannelId| {
            let ChannelId::Fx(fx) = target else {
                unreachable!("project FX send")
            };
            let mode = song.send_mode(source, target).expect("stored send mode");
            let level_db = value(Param::Send(source, target));
            let pan = value(Param::SendPan(source, target));
            (fx, level_db, mode, pan)
        };
        for channel in song.channels().iter().chain(song.mastering()) {
            let id = channel.id();
            let reference = match id {
                ChannelId::Track(source) => {
                    for &(target, _) in channel.sends() {
                        let (target, level_db, mode, pan) = send(id, target);
                        wire.sends.push(SendEntry {
                            source,
                            target,
                            level_db,
                            enabled: mode.enabled,
                            pre_fader: mode.pre_fader,
                            pan_locked: mode.pan_locked,
                            pan,
                        });
                    }
                    ChannelRef::Track(source)
                }
                ChannelId::Group(group) => {
                    wire.groups.push(GroupEntry {
                        id: group,
                        name: channel.name().to_owned(),
                        gain_db: value(Param::Gain(id)),
                        pan: value(Param::Pan(id)),
                        muted: song.muted(id),
                        solo: song.solo(id),
                        solo_safe: song.solo_safe(id),
                        open_in_muted_group: song.opened_by_hand(id),
                        output: stored_output(channel),
                        gain_automation: song.envelope(Param::Gain(id)).map(EnvelopeEntry::capture),
                        pan_automation: song.envelope(Param::Pan(id)).map(EnvelopeEntry::capture),
                        device_automation: DeviceEnvelopeEntry::capture(song, channel),
                    });
                    for &(target, _) in channel.sends() {
                        let (target, level_db, mode, pan) = send(id, target);
                        wire.group_sends.push(GroupSendEntry {
                            source: group,
                            target,
                            level_db,
                            enabled: mode.enabled,
                            pre_fader: mode.pre_fader,
                            pan_locked: mode.pan_locked,
                            pan,
                        });
                    }
                    ChannelRef::Group(group)
                }
                ChannelId::Fx(fx) => {
                    wire.returns.push(ReturnEntry {
                        id: fx,
                        name: channel.name().to_owned(),
                        gain_db: value(Param::Gain(id)),
                        pan: value(Param::Pan(id)),
                        muted: song.muted(id),
                        solo: song.solo(id),
                        solo_unsafe: !song.solo_safe(id),
                        open_in_muted_group: song.opened_by_hand(id),
                        output: stored_output(channel),
                    });
                    ChannelRef::Fx(fx)
                }
                ChannelId::Master => ChannelRef::Master,
                ChannelId::Mastering => {
                    wire.mastering = Some(MasteringEntry {
                        on: song.mastering_on(),
                        target_lufs: value(Param::MasteringTarget),
                    });
                    ChannelRef::Mastering
                }
                _ => unreachable!("project channel ID"),
            };
            for &device in channel.inserts() {
                let DeviceId::Plugin(uuid) = device else {
                    unreachable!("project insert ID")
                };
                let unit = song.plugin_state(device).expect("stored plug-in");
                let bypassed = song.bypassed(id, device);
                if let PluginKey::BuiltIn(effect) = unit.key() {
                    wire.inserts
                        .push(InsertEntry::BuiltIn(BuiltInInsertEntry::capture(
                            reference, uuid, *effect, unit, bypassed,
                        )));
                    continue;
                }
                let name = unit.name().to_owned();
                let state_base64 = EncodedState::encode(unit.state());
                let own_values = unit.own().to_vec();
                let sidechain = unit.sidechain().map(ChannelRef::new);
                wire.inserts.push(match unit.key() {
                    PluginKey::AudioUnit { component, version } => {
                        InsertEntry::AudioUnit(UnitInsertEntry {
                            channel: reference,
                            id: uuid,
                            component_type: component.component_type,
                            subtype: component.subtype,
                            manufacturer: component.manufacturer,
                            name,
                            version: *version,
                            state_base64,
                            bypassed,
                            own_values,
                            sidechain,
                        })
                    }
                    PluginKey::Clap { id, version, .. } => InsertEntry::Clap(ClapInsertEntry {
                        channel: reference,
                        id: uuid,
                        plugin: id.as_ref().to_owned(),
                        version: version.as_ref().to_owned(),
                        name,
                        state_base64,
                        bypassed,
                        own_values,
                        sidechain,
                    }),
                    PluginKey::Vst3 { class, version, .. } => InsertEntry::Vst3(Vst3InsertEntry {
                        channel: reference,
                        id: uuid,
                        vst3_class: ClassText(*class),
                        version: version.as_ref().to_owned(),
                        name,
                        state_base64,
                        bypassed,
                        own_values,
                        sidechain,
                    }),
                    PluginKey::BuiltIn(_) => unreachable!("captured above"),
                });
            }
        }
        (!wire.is_empty()).then_some(wire)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.returns.is_empty()
            && self.inserts.is_empty()
            && self.sends.is_empty()
            && self.groups.is_empty()
            && self.group_sends.is_empty()
            && self.mastering.is_none()
    }

    pub(super) fn has_mastering(&self) -> bool {
        self.mastering.is_some()
    }

    pub(super) fn has_buses_or_sidechains(&self) -> bool {
        !self.groups.is_empty()
            || !self.group_sends.is_empty()
            || self.returns.iter().any(|entry| entry.output.is_some())
            || self.inserts.iter().any(|entry| entry.sidechain().is_some())
    }

    pub(super) fn has_clap(&self) -> bool {
        self.inserts
            .iter()
            .any(|entry| matches!(entry, InsertEntry::Clap(_)))
    }

    pub(super) fn has_vst3(&self) -> bool {
        self.inserts
            .iter()
            .any(|entry| matches!(entry, InsertEntry::Vst3(_)))
    }

    pub(super) fn has_built_in(&self) -> bool {
        self.inserts
            .iter()
            .any(|entry| matches!(entry, InsertEntry::BuiltIn(_)))
    }

    pub(super) fn has_own_values(&self) -> bool {
        self.inserts.iter().any(|entry| match entry {
            InsertEntry::AudioUnit(entry) => !entry.own_values.is_empty(),
            InsertEntry::Clap(entry) => !entry.own_values.is_empty(),
            InsertEntry::Vst3(entry) => !entry.own_values.is_empty(),
            InsertEntry::BuiltIn(_) => false,
        })
    }

    pub(super) fn valid_values(&self) -> bool {
        let fader =
            |id, gain_db, pan| Param::Gain(id).accepts(gain_db) && Param::Pan(id).accepts(pan);
        let track_sends = self.sends.iter().map(|entry| {
            let source = ChannelId::Track(entry.source);
            (source, entry.target, entry.level_db, entry.pan)
        });
        let group_sends = self.group_sends.iter().map(|entry| {
            let source = ChannelId::Group(entry.source);
            (source, entry.target, entry.level_db, entry.pan)
        });
        self.mastering
            .as_ref()
            .is_none_or(|entry| Param::MasteringTarget.accepts(entry.target_lufs))
            && self
                .returns
                .iter()
                .all(|entry| fader(ChannelId::Fx(entry.id), entry.gain_db, entry.pan))
            && self
                .groups
                .iter()
                .all(|entry| fader(ChannelId::Group(entry.id), entry.gain_db, entry.pan))
            && track_sends
                .chain(group_sends)
                .all(|(source, target, level_db, pan)| {
                    let target = ChannelId::Fx(target);
                    Param::Send(source, target).accepts(level_db)
                        && Param::SendPan(source, target).accepts(pan)
                })
    }

    /// Adds the buses, inserts and sends to the tracks and Master in `channels`. The curves of
    /// group plug-ins join `device_curves`, to be restored with those of the tracks.
    pub(super) fn restore(
        self,
        channels: &mut Vec<Channel>,
        mix: &mut Mix,
        ids: &mut HashSet<Uuid>,
        tempo: &TempoMap,
        device_curves: &mut Vec<(ChannelId, DeviceEnvelopeEntry)>,
    ) -> Result<(), StorageError> {
        const INVALID_RETURN: StorageError = StorageError::Invalid("invalid FX return");
        const INVALID_GROUP: StorageError = StorageError::Invalid("invalid group");
        const INVALID_SEND: StorageError = StorageError::Invalid("invalid or duplicate send link");
        const INVALID_MASTERING: StorageError = StorageError::Invalid("invalid mastering");
        if self.returns.len() > MAX_FX_RETURNS {
            return Err(StorageError::Invalid("too many FX returns"));
        }
        if self.groups.len() > MAX_GROUPS {
            return Err(StorageError::Invalid("too many groups"));
        }
        channels.reserve(self.groups.len() + self.returns.len());
        for entry in self.groups {
            if !add_id(ids, entry.id) || !super::super::versions::valid_name(&entry.name) {
                return Err(INVALID_GROUP);
            }
            let id = ChannelId::Group(entry.id);
            let mut channel = Channel::plain(id, Arc::from(entry.name));
            channel.output = entry.output.map_or(ChannelId::Master, ChannelId::Group);
            channels.insert(channels.len() - 1, channel);
            mix.restore_channel(id, entry.gain_db, entry.pan, entry.muted);
            mix.restore_fader_curves(id, entry.gain_automation, entry.pan_automation, tempo)?;
            device_curves.extend(entry.device_automation.into_iter().map(|curve| (id, curve)));
            if entry.solo {
                mix.solo.insert(id);
            }
            if entry.open_in_muted_group {
                mix.open.insert(id);
            }
            mix.set_solo_safe(id, entry.solo_safe);
        }
        for entry in self.returns {
            if !add_id(ids, entry.id) || !super::super::versions::valid_name(&entry.name) {
                return Err(INVALID_RETURN);
            }
            let id = ChannelId::Fx(entry.id);
            let mut channel = Channel::plain(id, Arc::from(entry.name));
            channel.output = entry.output.map_or(ChannelId::Master, ChannelId::Group);
            channels.insert(channels.len() - 1, channel);
            mix.restore_channel(id, entry.gain_db, entry.pan, entry.muted);
            if entry.solo {
                mix.solo.insert(id);
            }
            if entry.open_in_muted_group {
                mix.open.insert(id);
            }
            mix.set_solo_safe(id, !entry.solo_unsafe);
        }
        // Joins the channels while its inserts are restored; it leaves again below.
        if self.mastering.is_some() {
            let id = ChannelId::Mastering;
            channels.push(Channel::plain(id, Arc::from("Mastering")));
        }
        let indices: HashMap<_, _> = channels
            .iter()
            .enumerate()
            .map(|(index, ch)| (ch.id(), index))
            .collect();
        let mut inserts = HashMap::<ChannelId, Vec<DeviceId>>::new();
        for entry in self.inserts {
            let sidechain = entry.sidechain().map(ChannelRef::id);
            let external = |key: PluginKey,
                            name: String,
                            state: EncodedState,
                            own: Vec<(u64, f64)>|
             -> Result<PluginState, StorageError> {
                Ok(PluginState::new(key, name, state.decode()?).with_own(own.into()))
            };
            let (channel, id, unit, bypassed, invalid) = match entry {
                InsertEntry::AudioUnit(entry) => (
                    entry.channel.id(),
                    entry.id,
                    external(
                        PluginKey::AudioUnit {
                            component: AuKey::new(
                                entry.component_type,
                                entry.subtype,
                                entry.manufacturer,
                            ),
                            version: entry.version,
                        },
                        entry.name,
                        entry.state_base64,
                        entry.own_values,
                    ),
                    entry.bypassed,
                    "invalid Audio Unit insert",
                ),
                InsertEntry::Clap(entry) => (
                    entry.channel.id(),
                    entry.id,
                    external(
                        PluginKey::Clap {
                            id: entry.plugin.into(),
                            version: entry.version.into(),
                            instrument: false,
                        },
                        entry.name,
                        entry.state_base64,
                        entry.own_values,
                    ),
                    entry.bypassed,
                    "invalid CLAP insert",
                ),
                InsertEntry::Vst3(entry) => (
                    entry.channel.id(),
                    entry.id,
                    external(
                        PluginKey::Vst3 {
                            class: entry.vst3_class.0,
                            version: entry.version.into(),
                            instrument: false,
                        },
                        entry.name,
                        entry.state_base64,
                        entry.own_values,
                    ),
                    entry.bypassed,
                    "invalid VST3 insert",
                ),
                InsertEntry::BuiltIn(entry) => {
                    const INVALID: &str = "invalid built-in effect";
                    (
                        entry.channel.id(),
                        entry.id,
                        entry.unit().ok_or(StorageError::Invalid(INVALID)),
                        entry.bypassed,
                        INVALID,
                    )
                }
            };
            if id == MASTERING_LIMITER {
                if channel != ChannelId::Mastering || self.mastering.is_none() || !ids.insert(id) {
                    return Err(INVALID_MASTERING);
                }
            } else if !indices.contains_key(&channel) || !add_id(ids, id) {
                return Err(StorageError::Invalid(invalid));
            }
            let unit = unit?.with_sidechain(sidechain);
            unit.validate()
                .map_err(|_| StorageError::Invalid(invalid))?;
            if channel == ChannelId::Mastering && sidechain.is_some() {
                return Err(INVALID_MASTERING);
            }
            // A source that is gone is kept; the effect hears silence.
            if sidechain.is_some_and(|source| {
                matches!(source, ChannelId::Master | ChannelId::Mastering) || source == channel
            }) {
                return Err(StorageError::Invalid("invalid sidechain"));
            }
            mix.units.insert(id, unit);
            let device = DeviceId::Plugin(id);
            inserts.entry(channel).or_default().push(device);
            if bypassed {
                mix.bypassed.insert((channel, device));
            }
        }
        for (id, chain) in inserts {
            channels[indices[&id]].inserts = chain.into();
        }
        if let Some(entry) = self.mastering {
            let channel = channels.pop().expect("the mastering channel");
            let limiter = DeviceId::Plugin(MASTERING_LIMITER);
            let ends_in_limiter = channel.inserts.last() == Some(&limiter)
                && !mix.bypassed.contains(&(ChannelId::Mastering, limiter))
                && mix.units.get(&MASTERING_LIMITER).is_some_and(|unit| {
                    matches!(unit.key(), PluginKey::BuiltIn(BuiltInEffect::Limiter))
                });
            if !ends_in_limiter {
                return Err(INVALID_MASTERING);
            }
            mix.values.insert(Param::MasteringTarget, entry.target_lufs);
            mix.mastering = Some(Mastering {
                on: entry.on,
                channel,
            });
        }
        let mut sends = HashMap::<ChannelId, Vec<(ChannelId, f32)>>::new();
        let track_sends = self.sends.into_iter().map(|entry| {
            let mode = SendMode {
                enabled: entry.enabled,
                pre_fader: entry.pre_fader,
                pan_locked: entry.pan_locked,
            };
            let source = ChannelId::Track(entry.source);
            (source, entry.target, entry.level_db, entry.pan, mode)
        });
        let group_sends = self.group_sends.into_iter().map(|entry| {
            let mode = SendMode {
                enabled: entry.enabled,
                pre_fader: entry.pre_fader,
                pan_locked: entry.pan_locked,
            };
            let source = ChannelId::Group(entry.source);
            (source, entry.target, entry.level_db, entry.pan, mode)
        });
        for (source, target, level_db, pan, mode) in track_sends.chain(group_sends) {
            let target = ChannelId::Fx(target);
            if !indices.contains_key(&source)
                || !indices.contains_key(&target)
                || mix.send_mode(source, target).is_some()
            {
                return Err(INVALID_SEND);
            }
            mix.set_send(source, target, level_db, pan, mode);
            sends.entry(source).or_default().push((target, 0.));
        }
        for (id, sends) in sends {
            channels[indices[&id]].sends = sends.into();
        }
        Ok(())
    }
}
