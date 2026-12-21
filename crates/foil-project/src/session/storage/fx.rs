use base64::{Engine as _, engine::general_purpose::STANDARD};
use uuid::{Uuid, Variant, Version};

use super::*;
use crate::session::routing::{AuKey, MAX_AU_STATE_BYTES, MAX_FX_RETURNS};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FxWire {
    returns: Vec<ReturnEntry>,
    inserts: Vec<InsertEntry>,
    sends: Vec<SendEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum ChannelRef {
    Track(u64),
    Fx(Uuid),
    Master,
}

impl ChannelRef {
    fn id(self) -> ChannelId {
        match self {
            Self::Track(id) => ChannelId::Track(id),
            Self::Fx(id) => ChannelId::Fx(id),
            Self::Master => ChannelId::Master,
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InsertEntry {
    channel: ChannelRef,
    id: Uuid,
    component_type: u32,
    subtype: u32,
    manufacturer: u32,
    name: String,
    version: u32,
    state_base64: EncodedState,
    bypassed: bool,
}

#[derive(Clone, PartialEq)]
struct EncodedState(Arc<str>);

impl std::fmt::Debug for EncodedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<opaque AU state>")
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
    fn decode(&self) -> Result<Arc<[u8]>, StorageError> {
        const INVALID_STATE: StorageError =
            StorageError::Invalid("invalid Audio Unit state or size");
        if self.0.len() > MAX_AU_STATE_BYTES.div_ceil(3) * 4 {
            return Err(INVALID_STATE);
        }
        let state = STANDARD
            .decode(self.0.as_bytes())
            .map_err(|_| INVALID_STATE)?;
        if state.len() > MAX_AU_STATE_BYTES {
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

impl FxWire {
    pub(super) fn capture(song: &SongSnapshot) -> Option<Self> {
        let mut wire = Self {
            returns: Vec::new(),
            inserts: Vec::new(),
            sends: Vec::new(),
        };
        let value = |param| song.value(param).expect("stored routing value");
        for channel in song.channels() {
            let id = channel.id();
            let reference = match id {
                ChannelId::Track(source) => {
                    for &(target, _) in channel.sends() {
                        let ChannelId::Fx(fx) = target else {
                            unreachable!("project FX send")
                        };
                        let mode = song.send_mode(id, target).expect("stored send mode");
                        wire.sends.push(SendEntry {
                            source,
                            target: fx,
                            level_db: value(Param::Send(id, target)),
                            enabled: mode.enabled,
                            pre_fader: mode.pre_fader,
                            pan_locked: mode.pan_locked,
                            pan: value(Param::SendPan(id, target)),
                        });
                    }
                    ChannelRef::Track(source)
                }
                ChannelId::Fx(fx) => {
                    wire.returns.push(ReturnEntry {
                        id: fx,
                        name: channel.name().to_owned(),
                        gain_db: value(Param::Gain(id)),
                        pan: value(Param::Pan(id)),
                        muted: song.muted(id),
                    });
                    ChannelRef::Fx(fx)
                }
                ChannelId::Master => ChannelRef::Master,
                _ => unreachable!("project channel ID"),
            };
            for &device in channel.inserts() {
                let DeviceId::AudioUnit(uuid) = device else {
                    unreachable!("project insert ID")
                };
                let unit = song.au_state(device).expect("stored Audio Unit");
                let key = unit.key();
                wire.inserts.push(InsertEntry {
                    channel: reference,
                    id: uuid,
                    component_type: key.component_type,
                    subtype: key.subtype,
                    manufacturer: key.manufacturer,
                    name: unit.name().to_owned(),
                    version: unit.version(),
                    state_base64: EncodedState(STANDARD.encode(unit.state()).into()),
                    bypassed: song.bypassed(id, device),
                });
            }
        }
        (!wire.is_empty()).then_some(wire)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.returns.is_empty() && self.inserts.is_empty() && self.sends.is_empty()
    }

    pub(super) fn valid_values(&self) -> bool {
        self.returns.iter().all(|entry| {
            let id = ChannelId::Fx(entry.id);
            valid_param(Param::Gain(id), entry.gain_db) && valid_param(Param::Pan(id), entry.pan)
        }) && self.sends.iter().all(|entry| {
            let source = ChannelId::Track(entry.source);
            let target = ChannelId::Fx(entry.target);
            valid_param(Param::Send(source, target), entry.level_db)
                && valid_param(Param::SendPan(source, target), entry.pan)
        })
    }

    pub(super) fn restore(
        self,
        channels: &mut Vec<Channel>,
        mix: &mut Mix,
    ) -> Result<(), StorageError> {
        const INVALID_RETURN: StorageError = StorageError::Invalid("invalid FX return");
        const INVALID_INSERT: StorageError = StorageError::Invalid("invalid Audio Unit insert");
        const INVALID_SEND: StorageError = StorageError::Invalid("invalid or duplicate send link");
        fn add_id(ids: &mut HashSet<Uuid>, id: Uuid) -> bool {
            id.get_version() == Some(Version::Random)
                && id.get_variant() == Variant::RFC4122
                && ids.insert(id)
        }
        if self.returns.len() > MAX_FX_RETURNS {
            return Err(StorageError::Invalid("too many FX returns"));
        }
        let mut ids = HashSet::new();
        let master_ix = channels.len() - 1;
        channels.reserve(self.returns.len());
        for (index, entry) in self.returns.into_iter().enumerate() {
            if !add_id(&mut ids, entry.id) || !super::super::versions::valid_name(&entry.name) {
                return Err(INVALID_RETURN);
            }
            let id = ChannelId::Fx(entry.id);
            channels.insert(master_ix + index, Channel::plain(id, Arc::from(entry.name)));
            mix.restore_channel(id, entry.gain_db, entry.pan, entry.muted);
        }
        let indices: HashMap<_, _> = channels
            .iter()
            .enumerate()
            .map(|(index, ch)| (ch.id(), index))
            .collect();
        let mut inserts = HashMap::<ChannelId, Vec<DeviceId>>::new();
        for entry in self.inserts {
            let channel = entry.channel.id();
            if !indices.contains_key(&channel) || !add_id(&mut ids, entry.id) {
                return Err(INVALID_INSERT);
            }
            let unit = AuState::new(
                AuKey::new(entry.component_type, entry.subtype, entry.manufacturer),
                entry.name,
                entry.version,
                entry.state_base64.decode()?,
            );
            unit.validate().map_err(|_| INVALID_INSERT)?;
            mix.units.insert(entry.id, unit);
            let device = DeviceId::AudioUnit(entry.id);
            inserts.entry(channel).or_default().push(device);
            if entry.bypassed {
                mix.bypassed.insert((channel, device));
            }
        }
        for (id, chain) in inserts {
            channels[indices[&id]].inserts = chain.into();
        }
        let mut sends = HashMap::<ChannelId, Vec<(ChannelId, f32)>>::new();
        for entry in self.sends {
            let source = ChannelId::Track(entry.source);
            let target = ChannelId::Fx(entry.target);
            if !indices.contains_key(&source)
                || !indices.contains_key(&target)
                || mix.send_mode(source, target).is_some()
            {
                return Err(INVALID_SEND);
            }
            mix.set_send(
                source,
                target,
                entry.level_db,
                entry.pan,
                SendMode {
                    enabled: entry.enabled,
                    pre_fader: entry.pre_fader,
                    pan_locked: entry.pan_locked,
                },
            );
            sends.entry(source).or_default().push((target, 0.));
        }
        for (id, sends) in sends {
            channels[indices[&id]].sends = sends.into();
        }
        Ok(())
    }
}
