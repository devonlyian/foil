use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
};

use super::{
    effects::{BuiltInEffect, EffectParameter, MASTERING_LIMITER},
    *,
};

pub const MAX_FX_RETURNS: usize = MAX_SOURCE_TRACKS;
pub const MAX_GROUPS: usize = 64;
/// The finite stored endpoint of an FX send. This value represents silence, not −96 dB of gain.
pub const SEND_SILENCE_DB: f32 = -96.;
// Leave room within the project size limit for Base64 expansion and the rest of the document.
pub const MAX_PLUGIN_STATE_BYTES: usize = 32 * 1024 * 1024;
const MAX_KEY_TEXT_BYTES: usize = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub struct AuKey {
    pub component_type: u32,
    pub subtype: u32,
    pub manufacturer: u32,
}

impl AuKey {
    pub const fn new(component_type: u32, subtype: u32, manufacturer: u32) -> Self {
        Self {
            component_type,
            subtype,
            manufacturer,
        }
    }
}

/// The class ID of a VST3 plug-in, in the byte order of its text form. That order is the same on
/// every system, unlike the bytes a plug-in keeps in memory.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Vst3Class([u8; 16]);

impl Vst3Class {
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn bytes(self) -> [u8; 16] {
        self.0
    }
}

impl fmt::Display for Vst3Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02X}"))
    }
}

impl fmt::Debug for Vst3Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Vst3Class {
    type Err = EditError;

    /// Takes only the form that [`Display`](fmt::Display) writes, so one class has one text.
    fn from_str(text: &str) -> Result<Self, EditError> {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        };
        let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
            return Err(EditError::InvalidPlugin);
        };
        let bytes: Option<Vec<u8>> = pairs
            .iter()
            .map(|&[high, low]| Some(digit(high)? << 4 | digit(low)?))
            .collect();
        bytes
            .and_then(|bytes| bytes.try_into().ok())
            .map(Self)
            .ok_or(EditError::InvalidPlugin)
    }
}

/// The plug-in a device was made with, in the identity its own format defines.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PluginKey {
    AudioUnit {
        component: AuKey,
        version: u32,
    },
    Clap {
        id: Arc<str>,
        version: Arc<str>,
        instrument: bool,
    },
    Vst3 {
        class: Vst3Class,
        version: Arc<str>,
        instrument: bool,
    },
    /// An effect Foil processes itself.
    BuiltIn(BuiltInEffect),
}

impl PluginKey {
    pub const fn built_in(&self) -> Option<BuiltInEffect> {
        match self {
            Self::BuiltIn(effect) => Some(*effect),
            _ => None,
        }
    }

    pub fn is_instrument(&self) -> bool {
        match self {
            Self::AudioUnit { component, .. } => component.component_type.to_be_bytes() == *b"aumu",
            Self::Clap { instrument, .. } | Self::Vst3 { instrument, .. } => *instrument,
            Self::BuiltIn(_) => false,
        }
    }

    /// Whether two devices load the same plug-in, so one's settings belong to the other.
    /// CLAP and VST3 let another installed version read the same settings; Audio Units pin theirs.
    pub fn same_plugin(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Clap { id, instrument, .. },
                Self::Clap {
                    id: other_id,
                    instrument: other_instrument,
                    ..
                },
            ) => id == other_id && instrument == other_instrument,
            (
                Self::Vst3 {
                    class, instrument, ..
                },
                Self::Vst3 {
                    class: other_class,
                    instrument: other_instrument,
                    ..
                },
            ) => class == other_class && instrument == other_instrument,
            _ => self == other,
        }
    }

    /// The version a CLAP or VST3 plug-in had when its settings were last saved. It may be empty.
    pub const fn saved_version(&self) -> Option<&Arc<str>> {
        match self {
            Self::AudioUnit { .. } | Self::BuiltIn(_) => None,
            Self::Clap { version, .. } | Self::Vst3 { version, .. } => Some(version),
        }
    }

    pub fn is_valid(&self) -> bool {
        match self {
            Self::AudioUnit { component, .. } => {
                matches!(
                    &component.component_type.to_be_bytes(),
                    b"aufx" | b"aumf" | b"aumu"
                ) && component.subtype != 0
                    && component.manufacturer != 0
            }
            Self::Clap { id, version, .. } => {
                (1..=MAX_KEY_TEXT_BYTES).contains(&id.len())
                    && version.len() <= MAX_KEY_TEXT_BYTES
                    && !id.chars().chain(version.chars()).any(char::is_control)
            }
            Self::Vst3 { class, version, .. } => {
                class.0 != [0; 16]
                    && version.len() <= MAX_KEY_TEXT_BYTES
                    && !version.chars().any(char::is_control)
            }
            Self::BuiltIn(_) => true,
        }
    }
}

/// Plug-in parameters by address, in the plug-in's own units.
pub type ParameterValues = Arc<[(u64, f64)]>;

#[derive(Clone, PartialEq)]
pub struct PluginState {
    key: PluginKey,
    name: Arc<str>,
    state: Arc<[u8]>,
    own: ParameterValues,
    sidechain: Option<ChannelId>,
}

impl PluginState {
    pub fn new(key: PluginKey, name: impl Into<Arc<str>>, state: Arc<[u8]>) -> Self {
        Self {
            key,
            name: name.into(),
            state,
            own: Arc::default(),
            sidechain: None,
        }
    }

    /// The channel this effect listens to. It may name a channel the project no longer has.
    pub fn with_sidechain(self, sidechain: Option<ChannelId>) -> Self {
        Self { sidechain, ..self }
    }

    /// The values parameters have without their curves, when the settings were captured while the
    /// curves moved them. Settings are opaque, so a curve's value cannot be taken back out of them.
    pub fn with_own(self, own: ParameterValues) -> Self {
        Self { own, ..self }
    }

    pub const fn key(&self) -> &PluginKey {
        &self.key
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn shared_name(&self) -> Arc<str> {
        Arc::clone(&self.name)
    }

    pub const fn state(&self) -> &Arc<[u8]> {
        &self.state
    }

    pub const fn own(&self) -> &ParameterValues {
        &self.own
    }

    pub const fn sidechain(&self) -> Option<ChannelId> {
        self.sidechain
    }

    pub(super) fn set_sidechain(&mut self, sidechain: Option<ChannelId>) {
        self.sidechain = sidechain;
    }

    /// Instruments, the de-esser, the limiter, the reverb and the delay have no detector input.
    fn takes_sidechain(&self) -> bool {
        !self.key.is_instrument()
            && !matches!(
                self.key.built_in(),
                Some(
                    BuiltInEffect::DeEsser
                        | BuiltInEffect::Limiter
                        | BuiltInEffect::Reverb
                        | BuiltInEffect::Delay
                )
            )
    }

    /// The value of a built-in effect's parameter, without any curve.
    pub fn setting(&self, parameter: EffectParameter) -> Option<f32> {
        if self.key.built_in() != Some(parameter.effect()) {
            return None;
        }
        self.own
            .get(parameter.index())
            .map(|&(_, value)| value as f32)
    }

    /// The caller has checked that this effect has `parameter` and that it accepts `value`.
    pub(super) fn set_setting(&mut self, parameter: EffectParameter, value: f32) {
        Arc::make_mut(&mut self.own)[parameter.index()].1 = f64::from(value);
    }

    pub(super) fn validate(&self) -> Result<(), EditError> {
        if self.key.is_instrument() {
            return Err(EditError::InvalidPlugin);
        }
        self.validate_common()
    }

    pub(super) fn validate_instrument(&self) -> Result<(), EditError> {
        if !self.key.is_instrument() {
            return Err(EditError::InvalidPlugin);
        }
        self.validate_common()
    }

    fn validate_common(&self) -> Result<(), EditError> {
        if !self.key.is_valid() || !versions::valid_name(self.name()) {
            return Err(EditError::InvalidPlugin);
        }
        if self.sidechain.is_some() && !self.takes_sidechain() {
            return Err(EditError::InvalidSidechain);
        }
        match self.key.built_in() {
            // Projects store only the effect's id, so another name would not survive a reload.
            Some(effect) if self.name() != effect.name() => Err(EditError::InvalidPlugin),
            Some(effect) => validate_built_in(effect, &self.state, &self.own),
            None => {
                validate_state(&self.state)?;
                validate_own(&self.own)
            }
        }
    }
}

impl fmt::Debug for PluginState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginState")
            .field("key", &self.key)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn validate_state(state: &[u8]) -> Result<(), EditError> {
    if state.len() > MAX_PLUGIN_STATE_BYTES {
        return Err(EditError::PluginStateSize);
    }
    Ok(())
}

fn validate_own(own: &[(u64, f64)]) -> Result<(), EditError> {
    if own.len() > automation::MAX_DEVICE_CURVES
        || own.iter().any(|(_, value)| !value.is_finite())
        || own.windows(2).any(|pair| pair[0].0 >= pair[1].0)
    {
        return Err(EditError::InvalidPlugin);
    }
    Ok(())
}

/// A built-in effect keeps no opaque settings and a value for each of its parameters.
fn validate_built_in(
    effect: BuiltInEffect,
    state: &[u8],
    own: &[(u64, f64)],
) -> Result<(), EditError> {
    let mut values = own.iter();
    let complete = effect.parameters().all(|parameter| {
        values.next().is_some_and(|&(address, value)| {
            address == parameter.address() && parameter.accepts(value as f32)
        })
    });
    if !state.is_empty() || !complete || values.next().is_some() {
        return Err(EditError::InvalidPlugin);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SendMode {
    pub enabled: bool,
    pub pre_fader: bool,
    pub pan_locked: bool,
}

impl Default for SendMode {
    fn default() -> Self {
        Self {
            enabled: true,
            pre_fader: false,
            pan_locked: true,
        }
    }
}

#[derive(Clone)]
pub enum RoutingOp {
    Insert {
        channel: ChannelId,
        index: usize,
        unit: PluginState,
    },
    Remove {
        channel: ChannelId,
        device: DeviceId,
    },
    Move {
        channel: ChannelId,
        device: DeviceId,
        index: usize,
    },
    State {
        channel: ChannelId,
        device: DeviceId,
        state: Arc<[u8]>,
        /// See [`PluginState::own`].
        own: ParameterValues,
        /// The CLAP version that wrote `state`. Audio Units keep the one they were made with.
        version: Option<Arc<str>>,
    },
    SetInstrument {
        channel: ChannelId,
        unit: Option<PluginState>,
    },
    AddReturn {
        source: Option<ChannelId>,
        unit: PluginState,
    },
    RemoveReturn(ChannelId),
    Connect {
        source: ChannelId,
        target: ChannelId,
    },
    Disconnect {
        source: ChannelId,
        target: ChannelId,
    },
    SendMode {
        source: ChannelId,
        target: ChannelId,
        enabled: bool,
        pre_fader: bool,
        pan_locked: bool,
    },
    AddGroup {
        name: Arc<str>,
        /// The channels that play into the new group.
        members: Vec<ChannelId>,
    },
    RemoveGroup(ChannelId),
    RenameGroup {
        channel: ChannelId,
        name: Arc<str>,
    },
    SetOutput {
        channel: ChannelId,
        output: ChannelId,
    },
    SetSidechain {
        channel: ChannelId,
        device: DeviceId,
        source: Option<ChannelId>,
    },
    /// Turns the mastering stage on or off. The first time, it gets its limiter and target.
    Mastering(bool),
}

#[derive(Clone)]
pub struct RoutingEdit {
    origin: u64,
    revision: u64,
    operation: RoutingOp,
}

impl RoutingEdit {
    pub fn new(session: &Session, operation: RoutingOp) -> Self {
        Self {
            origin: session.origin(),
            revision: session.revision(),
            operation,
        }
    }
}

impl fmt::Debug for RoutingEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoutingEdit")
            .field("origin", &self.origin)
            .field("revision", &self.revision)
            .field("action", &RoutingAction::from(&self.operation))
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingAction {
    Insert,
    Remove,
    Move,
    State,
    SetInstrument,
    AddReturn,
    RemoveReturn,
    Connect,
    Disconnect,
    SendMode,
    AddGroup,
    RemoveGroup,
    RenameGroup,
    SetOutput,
    SetSidechain,
    Mastering,
}

impl From<&RoutingOp> for RoutingAction {
    fn from(value: &RoutingOp) -> Self {
        match value {
            RoutingOp::Insert { .. } => Self::Insert,
            RoutingOp::Remove { .. } => Self::Remove,
            RoutingOp::Move { .. } => Self::Move,
            RoutingOp::State { .. } => Self::State,
            RoutingOp::SetInstrument { .. } => Self::SetInstrument,
            RoutingOp::AddReturn { .. } => Self::AddReturn,
            RoutingOp::RemoveReturn(_) => Self::RemoveReturn,
            RoutingOp::Connect { .. } => Self::Connect,
            RoutingOp::Disconnect { .. } => Self::Disconnect,
            RoutingOp::SendMode { .. } => Self::SendMode,
            RoutingOp::AddGroup { .. } => Self::AddGroup,
            RoutingOp::RemoveGroup(_) => Self::RemoveGroup,
            RoutingOp::RenameGroup { .. } => Self::RenameGroup,
            RoutingOp::SetOutput { .. } => Self::SetOutput,
            RoutingOp::SetSidechain { .. } => Self::SetSidechain,
            RoutingOp::Mastering(_) => Self::Mastering,
        }
    }
}

#[derive(Debug, Clone)]
struct RoutingState {
    channels: Arc<Vec<Channel>>,
    mix: Arc<Mix>,
}

/// An atomic routing change. Both sides share immutable channels and AU document state.
#[derive(Debug, Clone)]
pub struct RoutingDelta {
    before: RoutingState,
    after: RoutingState,
    action: RoutingAction,
    channel: ChannelId,
    device: Option<DeviceId>,
    target: Option<ChannelId>,
}

impl RoutingDelta {
    pub const fn action(&self) -> RoutingAction {
        self.action
    }

    /// Whether mastering is on afterwards.
    pub fn mastering_on(&self) -> bool {
        self.after
            .mix
            .mastering
            .as_ref()
            .is_some_and(|stage| stage.on)
    }

    pub fn is_instrument_state(&self) -> bool {
        self.action == RoutingAction::State
            && self.device.is_some()
            && self.channel().instrument_device() == self.device
    }

    pub fn channel(&self) -> &Channel {
        self.find_channel(self.channel)
            .expect("routing edit subject exists on at least one side")
    }

    pub fn target(&self) -> Option<&Channel> {
        self.target.and_then(|id| self.find_channel(id))
    }

    pub fn device_name(&self) -> Option<&str> {
        self.device.and_then(|device| self.find_device_name(device))
    }

    pub fn find_device_name(&self, device: DeviceId) -> Option<&str> {
        self.after
            .mix
            .device_name(device)
            .or_else(|| self.before.mix.device_name(device))
    }

    pub fn find_channel(&self, id: ChannelId) -> Option<&Channel> {
        let mastering = [&self.after, &self.before]
            .into_iter()
            .filter_map(|state| state.mix.mastering.as_ref())
            .map(|stage| &stage.channel);
        self.after
            .channels
            .iter()
            .chain(self.before.channels.iter())
            .chain(mastering)
            .find(|channel| channel.id == id)
    }
}

impl Mix {
    pub(super) fn plugin_state(&self, device: DeviceId) -> Option<&PluginState> {
        let DeviceId::Plugin(id) = device else {
            return None;
        };
        self.units.get(&id)
    }

    pub(super) fn device_name(&self, device: DeviceId) -> Option<&str> {
        device
            .demo_name()
            .or_else(|| self.plugin_state(device).map(PluginState::name))
    }

    pub(super) fn send_mode(&self, source: ChannelId, target: ChannelId) -> Option<SendMode> {
        self.send_modes.get(&(source, target)).copied()
    }

    pub(super) fn set_send(
        &mut self,
        source: ChannelId,
        target: ChannelId,
        level_db: f32,
        pan: f32,
        mode: SendMode,
    ) {
        self.values.insert(Param::Send(source, target), level_db);
        self.values.insert(Param::SendPan(source, target), pan);
        self.send_modes.insert((source, target), mode);
    }

    fn remove_send(&mut self, source: ChannelId, target: ChannelId) {
        self.values.remove(&Param::Send(source, target));
        self.values.remove(&Param::SendPan(source, target));
        self.send_modes.remove(&(source, target));
    }

    /// Drops the plug-ins of a removed channel with their curves and bypass flags.
    fn remove_inserts(&mut self, channel: ChannelId, inserts: &[DeviceId]) {
        for &device in inserts {
            if let DeviceId::Plugin(id) = device {
                self.units.remove(&id);
                self.take_device_curves(id);
            }
            self.bypassed.remove(&(channel, device));
        }
    }
}

impl Channel {
    pub(super) fn add_send(&mut self, target: ChannelId) {
        let mut sends = self.sends.to_vec();
        sends.push((target, 0.));
        self.sends = sends.into();
    }

    fn remove_send(&mut self, target: ChannelId) {
        self.sends = self
            .sends
            .iter()
            .copied()
            .filter(|&(id, _)| id != target)
            .collect();
    }
}

pub(super) fn next_id(channels: &[Channel], mix: &Mix) -> Uuid {
    loop {
        let id = Uuid::new_v4();
        if id != MASTERING_LIMITER
            && !mix.knows_unit(id)
            && !channels.iter().any(
                |row| matches!(row.id, ChannelId::Fx(used) | ChannelId::Group(used) if used == id),
            )
        {
            return id;
        }
    }
}

/// A connection audio follows from one channel to another.
#[derive(Debug, Clone, Copy)]
pub(super) struct RouteEdge {
    pub from: ChannelId,
    pub to: ChannelId,
    pub kind: RouteKind,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum RouteKind {
    Output,
    Send,
    /// The effect `DeviceId` on the receiving channel listens to the sending one.
    Sidechain(DeviceId),
}

pub(super) fn route_edges<'a>(
    channels: &'a [Channel],
    units: &'a BTreeMap<Uuid, PluginState>,
) -> impl Iterator<Item = RouteEdge> + 'a {
    channels.iter().flat_map(move |channel| {
        let id = channel.id;
        let played = (id != ChannelId::Master).then(|| {
            std::iter::once((channel.output, RouteKind::Output))
                .chain(channel.sends.iter().map(|&(to, _)| (to, RouteKind::Send)))
                .map(move |(to, kind)| RouteEdge { from: id, to, kind })
        });
        let heard = channel.inserts.iter().filter_map(move |&device| {
            let DeviceId::Plugin(unit) = device else {
                return None;
            };
            let from = units.get(&unit)?.sidechain?;
            let kind = RouteKind::Sidechain(device);
            Some(RouteEdge { from, to: id, kind })
        });
        played.into_iter().flatten().chain(heard)
    })
}

/// The connections that leave each channel, among those with both ends in `channels`.
fn adjacency(
    channels: &[Channel],
    units: &BTreeMap<Uuid, PluginState>,
) -> BTreeMap<ChannelId, Vec<RouteEdge>> {
    let known: BTreeSet<_> = channels.iter().map(Channel::id).collect();
    let mut next = BTreeMap::<_, Vec<_>>::new();
    for edge in route_edges(channels, units)
        .filter(|edge| known.contains(&edge.from) && known.contains(&edge.to))
    {
        next.entry(edge.from).or_default().push(edge);
    }
    next
}

/// Whether audio leaving `from` arrives at `to`, now or once every frozen track plays its original.
fn reaches(channels: &[Channel], mix: &Mix, from: ChannelId, to: ChannelId) -> bool {
    let (channels, units) = mix.routes(channels);
    let next = adjacency(&channels, &units);
    let mut seen = BTreeSet::new();
    let mut pending = vec![from];
    while let Some(id) = pending.pop() {
        if id == to {
            return true;
        }
        if seen.insert(id) {
            pending.extend(next.get(&id).into_iter().flatten().map(|edge| edge.to));
        }
    }
    false
}

/// The connections of one loop that leads audio back to where it came from, if there is any.
pub(super) fn route_cycle(
    channels: &[Channel],
    units: &BTreeMap<Uuid, PluginState>,
) -> Option<Vec<RouteEdge>> {
    // On success `path` holds the loop, and nothing else.
    fn visit(
        id: ChannelId,
        next: &BTreeMap<ChannelId, Vec<RouteEdge>>,
        done: &mut BTreeSet<ChannelId>,
        path: &mut Vec<RouteEdge>,
    ) -> bool {
        if done.contains(&id) {
            return false;
        }
        if let Some(start) = path.iter().position(|edge| edge.from == id) {
            path.drain(..start);
            return true;
        }
        for &edge in next.get(&id).into_iter().flatten() {
            path.push(edge);
            if visit(edge.to, next, done, path) {
                return true;
            }
            path.pop();
        }
        done.insert(id);
        false
    }
    let next = adjacency(channels, units);
    let (mut done, mut path) = (BTreeSet::new(), Vec::new());
    channels
        .iter()
        .any(|channel| visit(channel.id, &next, &mut done, &mut path))
        .then_some(path)
}

impl RoutingState {
    fn channel_index(&self, channel: ChannelId) -> Result<usize, EditError> {
        self.channels
            .iter()
            .position(|row| row.id == channel)
            .ok_or(EditError::RoutingChannel(channel))
    }

    /// The inserts of a channel, or of the mastering stage.
    fn inserts(&self, channel: ChannelId) -> Result<&Arc<[DeviceId]>, EditError> {
        let row = if channel == ChannelId::Mastering {
            self.mix.mastering.as_ref().map(|stage| &stage.channel)
        } else {
            self.channels.iter().find(|row| row.id == channel)
        };
        row.map(|row| &row.inserts)
            .ok_or(EditError::RoutingChannel(channel))
    }

    fn inserts_mut(&mut self, channel: ChannelId) -> Result<&mut Arc<[DeviceId]>, EditError> {
        let row = if channel == ChannelId::Mastering {
            let mastering = &mut Arc::make_mut(&mut self.mix).mastering;
            mastering.as_mut().map(|stage| &mut stage.channel)
        } else {
            let channels = Arc::make_mut(&mut self.channels);
            channels.iter_mut().find(|row| row.id == channel)
        };
        row.map(|row| &mut row.inserts)
            .ok_or(EditError::RoutingChannel(channel))
    }

    fn device_index(
        &self,
        channel: ChannelId,
        device: DeviceId,
    ) -> Result<(usize, Uuid), EditError> {
        let inserts = self.inserts(channel)?;
        let DeviceId::Plugin(id) = device else {
            return Err(EditError::RoutingDevice);
        };
        let index = inserts
            .iter()
            .position(|&slot| slot == device)
            .ok_or(EditError::RoutingDevice)?;
        Ok((index, id))
    }

    fn source_index(&self, source: ChannelId) -> Result<usize, EditError> {
        if !source.can_send() {
            return Err(EditError::InvalidSend);
        }
        self.channel_index(source)
    }

    fn route_source(&self, source: ChannelId, target: ChannelId) -> Result<usize, EditError> {
        if !matches!(target, ChannelId::Fx(_)) {
            return Err(EditError::InvalidSend);
        }
        self.channel_index(target)?;
        self.source_index(source)
    }

    fn insert(
        &mut self,
        channel: ChannelId,
        index: usize,
        unit: PluginState,
        id: Uuid,
    ) -> Result<DeviceId, EditError> {
        let device = DeviceId::Plugin(id);
        let slot = self.inserts_mut(channel)?;
        let mut inserts = slot.to_vec();
        inserts.insert(index, device);
        *slot = inserts.into();
        Arc::make_mut(&mut self.mix).units.insert(id, unit);
        Ok(device)
    }

    fn connect(&mut self, source_ix: usize, target: ChannelId) {
        let channel = &mut Arc::make_mut(&mut self.channels)[source_ix];
        channel.add_send(target);
        Arc::make_mut(&mut self.mix).set_send(channel.id, target, 0., 0., SendMode::default());
    }

    /// Checks that `holder` can listen to `source`: another channel that exists and is not
    /// already fed by `holder`. The mastering stage listens to nothing.
    fn check_sidechain(&self, holder: ChannelId, source: ChannelId) -> Result<(), EditError> {
        if holder == ChannelId::Mastering
            || source == ChannelId::Master
            || source == holder
            || self.channel_index(source).is_err()
        {
            return Err(EditError::InvalidSidechain);
        }
        if reaches(&self.channels, &self.mix, holder, source) {
            return Err(EditError::RoutingCycle);
        }
        Ok(())
    }
}

impl Session {
    pub fn plugin_state(&self, device: DeviceId) -> Option<&PluginState> {
        self.mix.plugin_state(device)
    }

    pub fn device_name(&self, device: DeviceId) -> Option<&str> {
        self.mix.device_name(device)
    }

    pub fn send_mode(&self, source: ChannelId, target: ChannelId) -> Option<SendMode> {
        self.mix.send_mode(source, target)
    }

    /// Whether audio can be connected from `from` to `to` without feeding back into itself.
    pub fn can_route(&self, from: ChannelId, to: ChannelId) -> bool {
        from != to && !reaches(&self.channels, &self.mix, to, from)
    }

    /// Refuses to remove a channel that the original of a frozen track listens to.
    fn check_unheard(&self, channel: ChannelId) -> Result<(), EditError> {
        match self.mix.frozen_listener(channel) {
            Some(owner) => Err(EditError::PrintDependency(owner)),
            None => Ok(()),
        }
    }

    /// `id` has to be new: see [`next_id`].
    pub(super) fn prepare_insert(
        &self,
        channel: ChannelId,
        index: usize,
        unit: PluginState,
        id: Uuid,
    ) -> Result<RoutingDelta, EditError> {
        let before = RoutingState {
            channels: Arc::clone(&self.channels),
            mix: Arc::clone(&self.mix),
        };
        if self.is_frozen(channel) {
            return Err(EditError::FrozenTrack(channel));
        }
        let mut end = before.inserts(channel)?.len();
        // Nothing goes after the limiter that ends mastering.
        if channel == ChannelId::Mastering {
            end -= 1;
        }
        if index > end {
            return Err(EditError::RoutingIndex);
        }
        if id == MASTERING_LIMITER || self.mix.knows_unit(id) {
            return Err(EditError::RoutingDevice);
        }
        unit.validate()?;
        if let Some(source) = unit.sidechain {
            before.check_sidechain(channel, source)?;
        }
        let mut after = before.clone();
        let device = after.insert(channel, index, unit, id)?;
        Ok(RoutingDelta {
            before,
            after,
            action: RoutingAction::Insert,
            channel,
            device: Some(device),
            target: None,
        })
    }

    pub(super) fn prepare_routing(
        &self,
        edit: RoutingEdit,
    ) -> Result<Option<RoutingDelta>, EditError> {
        if self.origin != edit.origin || self.revision != edit.revision {
            return Err(EditError::StaleRouting);
        }
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        let before = RoutingState {
            channels: Arc::clone(&self.channels),
            mix: Arc::clone(&self.mix),
        };
        let mut after = before.clone();
        let action = RoutingAction::from(&edit.operation);
        let (channel, device, target) = match edit.operation {
            RoutingOp::Insert {
                channel,
                index,
                unit,
            } => {
                let id = next_id(&self.channels, &self.mix);
                return self.prepare_insert(channel, index, unit, id).map(Some);
            }
            RoutingOp::Remove { channel, device } => {
                let (old_ix, id) = after.device_index(channel, device)?;
                if channel == ChannelId::Mastering && id == MASTERING_LIMITER {
                    return Err(EditError::MasteringLimiter);
                }
                let slot = after.inserts_mut(channel)?;
                let mut inserts = slot.to_vec();
                inserts.remove(old_ix);
                *slot = inserts.into();
                let mix = Arc::make_mut(&mut after.mix);
                mix.units.remove(&id);
                mix.take_device_curves(id);
                mix.bypassed.remove(&(channel, device));
                (channel, Some(device), None)
            }
            RoutingOp::Move {
                channel,
                device,
                index,
            } => {
                let (old_ix, id) = after.device_index(channel, device)?;
                let len = after.inserts(channel)?.len();
                // The last place of mastering belongs to its limiter.
                if channel == ChannelId::Mastering && (id == MASTERING_LIMITER || index == len - 1)
                {
                    return Err(EditError::MasteringLimiter);
                }
                if index >= len {
                    return Err(EditError::RoutingIndex);
                }
                if old_ix == index {
                    return Ok(None);
                }
                let inserts = Arc::make_mut(after.inserts_mut(channel)?);
                if old_ix < index {
                    inserts[old_ix..=index].rotate_left(1);
                } else {
                    inserts[index..=old_ix].rotate_right(1);
                }
                (channel, Some(device), None)
            }
            RoutingOp::State {
                channel,
                device,
                state,
                own,
                version: installed,
            } => {
                let instrument = self.channel(channel).and_then(Channel::instrument_device);
                let id = match device {
                    DeviceId::Plugin(id) if instrument == Some(device) => id,
                    _ => after.device_index(channel, device)?.1,
                };
                let current = &self.mix.units[&id];
                // Its values change one by one, through `Command::SetEffect`.
                if current.key.built_in().is_some() {
                    return Err(EditError::InvalidPlugin);
                }
                validate_state(&state)?;
                validate_own(&own)?;
                if current.state == state && current.own == own {
                    return Ok(None);
                }
                let unit = Arc::make_mut(&mut after.mix)
                    .units
                    .get_mut(&id)
                    .expect("registered plug-in");
                unit.state = state;
                unit.own = own;
                if let (
                    PluginKey::Clap { version, .. } | PluginKey::Vst3 { version, .. },
                    Some(installed),
                ) = (&mut unit.key, installed)
                {
                    *version = installed;
                    if !unit.key.is_valid() {
                        return Err(EditError::InvalidPlugin);
                    }
                }
                (channel, Some(device), None)
            }
            RoutingOp::SetInstrument { channel, .. } if self.is_frozen(channel) => {
                return Err(EditError::FrozenTrack(channel));
            }
            RoutingOp::SetInstrument { channel, unit } => {
                let channel_ix = after.channel_index(channel)?;
                let row = &self.channels[channel_ix];
                if !row.is_instrument() {
                    return Err(EditError::RoutingChannel(channel));
                }
                let previous = row.instrument_device();
                let instrument = if let Some(unit) = unit {
                    unit.validate_instrument()?;
                    if previous
                        .and_then(|device| self.plugin_state(device))
                        .is_some_and(|old| {
                            (&old.key, &old.state, &old.own) == (&unit.key, &unit.state, &unit.own)
                        })
                    {
                        return Ok(None);
                    }
                    let id = next_id(&after.channels, &after.mix);
                    let name = unit.shared_name();
                    let mix = Arc::make_mut(&mut after.mix);
                    // Another preset of the same plug-in keeps the song's curves.
                    if let Some(DeviceId::Plugin(old)) = previous
                        && mix.units[&old].key.same_plugin(&unit.key)
                    {
                        for (address, envelope) in mix.take_device_curves(old) {
                            mix.envelopes.insert(
                                Param::Plugin {
                                    device: id,
                                    address,
                                },
                                envelope,
                            );
                        }
                    }
                    mix.units.insert(id, unit);
                    Instrument::Plugin { id, name }
                } else {
                    if matches!(row.instrument, Some(Instrument::BuiltIn(PIANO_NAME))) {
                        return Ok(None);
                    }
                    Instrument::BuiltIn(PIANO_NAME)
                };
                if let Some(DeviceId::Plugin(id)) = previous {
                    let mix = Arc::make_mut(&mut after.mix);
                    mix.units.remove(&id);
                    mix.take_device_curves(id);
                }
                let row = &mut Arc::make_mut(&mut after.channels)[channel_ix];
                row.instrument = Some(instrument);
                (channel, row.instrument_device().or(previous), None)
            }
            RoutingOp::AddReturn { source, unit } => {
                let source_ix = source
                    .map(|source| after.source_index(source))
                    .transpose()?;
                let return_count = self
                    .channels
                    .iter()
                    .filter(|row| matches!(row.id, ChannelId::Fx(_)))
                    .count();
                if return_count >= MAX_FX_RETURNS {
                    return Err(EditError::ReturnLimit(MAX_FX_RETURNS));
                }
                unit.validate()?;
                let id = ChannelId::Fx(next_id(&after.channels, &after.mix));
                let index = self.channels.len() - 1;
                Arc::make_mut(&mut after.channels)
                    .insert(index, Channel::plain(id, unit.shared_name()));
                let mix = Arc::make_mut(&mut after.mix);
                mix.values.insert(Param::Gain(id), 0.);
                mix.values.insert(Param::Pan(id), 0.);
                let sidechain = unit.sidechain;
                let device_id = next_id(&after.channels, &after.mix);
                let device = after.insert(id, 0, unit, device_id)?;
                if let Some(source_ix) = source_ix {
                    after.connect(source_ix, id);
                }
                // The new return has to exist before anything can be checked against it.
                if let Some(source) = sidechain {
                    after.check_sidechain(id, source)?;
                }
                (id, Some(device), None)
            }
            RoutingOp::RemoveReturn(channel) => {
                if !matches!(channel, ChannelId::Fx(_)) {
                    return Err(EditError::RoutingChannel(channel));
                }
                let index = after.channel_index(channel)?;
                self.check_unheard(channel)?;
                let channels = Arc::make_mut(&mut after.channels);
                let removed = channels.remove(index);
                let mix = Arc::make_mut(&mut after.mix);
                mix.remove_inserts(channel, &removed.inserts);
                for source in channels
                    .iter_mut()
                    .take_while(|source| source.id.can_send())
                {
                    if mix.send_mode(source.id, channel).is_some() {
                        source.remove_send(channel);
                        mix.remove_send(source.id, channel);
                    }
                }
                mix.muted.remove(&channel);
                mix.open.remove(&channel);
                mix.solo.remove(&channel);
                mix.safe_switched.remove(&channel);
                mix.values.remove(&Param::Gain(channel));
                mix.values.remove(&Param::Pan(channel));
                (channel, None, None)
            }
            RoutingOp::Connect { source, target } => {
                let source_ix = after.route_source(source, target)?;
                if self.send_mode(source, target).is_some() {
                    return Err(EditError::DuplicateSend);
                }
                if !self.can_route(source, target) {
                    return Err(EditError::RoutingCycle);
                }
                after.connect(source_ix, target);
                (source, None, Some(target))
            }
            RoutingOp::Disconnect { source, target } => {
                let source_ix = after.route_source(source, target)?;
                self.send_mode(source, target)
                    .ok_or(EditError::MissingSend)?;
                Arc::make_mut(&mut after.channels)[source_ix].remove_send(target);
                Arc::make_mut(&mut after.mix).remove_send(source, target);
                (source, None, Some(target))
            }
            RoutingOp::SendMode {
                source,
                target,
                enabled,
                pre_fader,
                pan_locked,
            } => {
                after.route_source(source, target)?;
                let before = self
                    .send_mode(source, target)
                    .ok_or(EditError::MissingSend)?;
                let mode = SendMode {
                    enabled,
                    pre_fader,
                    pan_locked,
                };
                if before == mode {
                    return Ok(None);
                }
                Arc::make_mut(&mut after.mix)
                    .send_modes
                    .insert((source, target), mode);
                (source, None, Some(target))
            }
            RoutingOp::AddGroup { name, members } => {
                if !versions::valid_name(&name) {
                    return Err(EditError::Invalid);
                }
                let groups = self.channels.iter().filter(|row| row.id.is_group()).count();
                if groups >= MAX_GROUPS {
                    return Err(EditError::GroupLimit(MAX_GROUPS));
                }
                // The group goes where its members already played, if they agree.
                let mut common = None;
                for (ix, &member) in members.iter().enumerate() {
                    let row = self
                        .channel(member)
                        .filter(|_| !matches!(member, ChannelId::Master | ChannelId::Mastering))
                        .ok_or(EditError::RoutingChannel(member))?;
                    if members[..ix].contains(&member) {
                        return Err(EditError::Invalid);
                    }
                    if *common.get_or_insert(row.output) != row.output {
                        common = Some(ChannelId::Master);
                    }
                }
                let id = ChannelId::Group(next_id(&after.channels, &after.mix));
                let channels = Arc::make_mut(&mut after.channels);
                for row in channels.iter_mut() {
                    if members.contains(&row.id) {
                        row.output = id;
                    }
                }
                let index = channels
                    .iter()
                    .take_while(|row| row.id.is_source() || row.id.is_group())
                    .count();
                let mut group = Channel::plain(id, name);
                group.output = common.unwrap_or(ChannelId::Master);
                channels.insert(index, group);
                let mix = Arc::make_mut(&mut after.mix);
                mix.values.insert(Param::Gain(id), 0.);
                mix.values.insert(Param::Pan(id), 0.);
                (id, None, None)
            }
            RoutingOp::RemoveGroup(channel) => {
                if !channel.is_group() {
                    return Err(EditError::RoutingChannel(channel));
                }
                let index = after.channel_index(channel)?;
                self.check_unheard(channel)?;
                let channels = Arc::make_mut(&mut after.channels);
                let removed = channels.remove(index);
                for row in channels.iter_mut() {
                    if row.output == channel {
                        row.output = removed.output;
                    }
                }
                let mix = Arc::make_mut(&mut after.mix);
                mix.remove_inserts(channel, &removed.inserts);
                for &(target, _) in removed.sends.iter() {
                    mix.remove_send(channel, target);
                }
                mix.muted.remove(&channel);
                mix.open.remove(&channel);
                mix.solo.remove(&channel);
                mix.safe_switched.remove(&channel);
                for param in [Param::Gain(channel), Param::Pan(channel)] {
                    mix.values.remove(&param);
                    mix.envelopes.remove(&param);
                }
                (channel, None, None)
            }
            RoutingOp::RenameGroup { channel, name } => {
                if !channel.is_group() {
                    return Err(EditError::RoutingChannel(channel));
                }
                let index = after.channel_index(channel)?;
                if !versions::valid_name(&name) {
                    return Err(EditError::Invalid);
                }
                if self.channels[index].name == name {
                    return Ok(None);
                }
                Arc::make_mut(&mut after.channels)[index].name = name;
                (channel, None, None)
            }
            RoutingOp::SetOutput { channel, output } => {
                let index = after.channel_index(channel)?;
                let valid = output == ChannelId::Master
                    || output.is_group() && self.channel(output).is_some();
                if channel == ChannelId::Master || !valid {
                    return Err(EditError::InvalidOutput);
                }
                if self.channels[index].output == output {
                    return Ok(None);
                }
                if output.is_group() && !self.can_route(channel, output) {
                    return Err(EditError::RoutingCycle);
                }
                Arc::make_mut(&mut after.channels)[index].output = output;
                (channel, None, Some(output))
            }
            RoutingOp::SetSidechain {
                channel,
                device,
                source,
            } => {
                let (_, id) = after.device_index(channel, device)?;
                let current = &self.mix.units[&id];
                if current.sidechain == source {
                    return Ok(None);
                }
                if let Some(source) = source {
                    if !current.takes_sidechain() {
                        return Err(EditError::InvalidSidechain);
                    }
                    before.check_sidechain(channel, source)?;
                }
                Arc::make_mut(&mut after.mix)
                    .units
                    .get_mut(&id)
                    .expect("registered plug-in")
                    .set_sidechain(source);
                (channel, Some(device), source)
            }
            RoutingOp::Mastering(on) => {
                if self.mastering_on() == on {
                    return Ok(None);
                }
                let mix = Arc::make_mut(&mut after.mix);
                if let Some(stage) = &mut mix.mastering {
                    stage.on = on;
                } else {
                    let mut channel = Channel::plain(ChannelId::Mastering, "Mastering".into());
                    channel.inserts = Arc::from([DeviceId::Plugin(MASTERING_LIMITER)]);
                    mix.units
                        .insert(MASTERING_LIMITER, BuiltInEffect::Limiter.unit());
                    mix.values
                        .insert(Param::MasteringTarget, DEFAULT_TARGET_LUFS);
                    mix.mastering = Some(Mastering { on, channel });
                }
                (ChannelId::Mastering, None, None)
            }
        };
        Ok(Some(RoutingDelta {
            before,
            after,
            action,
            channel,
            device,
            target,
        }))
    }

    pub(super) fn write_routing(&mut self, delta: &RoutingDelta, forward: bool) {
        let state = if forward { &delta.after } else { &delta.before };
        self.channels = Arc::clone(&state.channels);
        self.mix = Arc::clone(&state.mix);
        if !matches!(delta.action, RoutingAction::State | RoutingAction::SendMode) {
            self.structure_revision += 1;
        }
    }
}

#[cfg(test)]
mod tests;
