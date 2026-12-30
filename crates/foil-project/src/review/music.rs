//! Arrangement and mix comparisons for History and Assistant.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::Hash,
    ops::Range,
    sync::Arc,
    time::SystemTime,
};

use uuid::Uuid;

use crate::{
    session::{
        Channel, ChannelId, Clip, ClipId, Crossfade, DeviceId, Material, MediaId, MediaSource,
        Param, PcmFormat, SourceInfo, Take, TakeId, TakeKind,
        automation::{AutomationPoint, Envelope, PluginParameter},
        midi::{EventId, MidiCc, MidiNote, MidiPhrase, MidiTake},
        output_groups,
        routing::{PluginKey, PluginState, SendMode},
        timing::{AudioAnchor, AudioPlacement, AudioTempo, FileTiming, MarkerBase, MarkerTrack},
        versions::{BranchId, CheckpointId, SongSnapshot},
    },
    time::{MeterChange, TempoMap, TempoPoint, Time},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChannelProperty {
    Presence,
    Name,
    Instrument,
    Order,
    Inserts,
    InsertOrder(DeviceId),
    InsertBypass(DeviceId),
    InsertState(DeviceId),
    Sidechain(DeviceId),
    SendMode(ChannelId),
    Output,
    Value(Param),
    Automation(Param),
    Mute,
    Solo,
    SoloSafe,
    /// Whether the mastering stage is turned on.
    Active,
    /// Which original a track that plays printed audio set aside.
    Frozen,
    /// Whether overlapping audio on the track plays together.
    PlayOverlaps,
    /// How the track's audio follows the song tempo.
    TempoMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClipProperty {
    Presence,
    Name,
    Position,
    Source,
    Value(Param),
    Mute,
    FadeIn,
    FadeOut,
    /// Which overlapping audio is in front.
    Layer,
    /// The part of the source that plays and its manual speed.
    Placement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TakeProperty {
    Presence,
    Position,
    Kind,
    Source,
    Gain,
    Placement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NoteProperty {
    Presence,
    Position,
    Duration,
    Channel,
    Pitch,
    Velocity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CcProperty {
    Presence,
    Position,
    Channel,
    Controller,
    Value,
}

/// A row's identity does not depend on its values, location, or whether A or B has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MusicChangeKey {
    /// The tempo points as one column.
    Tempo,
    /// The time signature changes as one column.
    Meter,
    /// The marker track as one column.
    Markers,
    /// The musical clock of an audio source both versions use.
    FileTiming(MediaId),
    /// Whether added audio tracks stretch to the song tempo.
    StretchNewTracks,
    Channel(ChannelId, ChannelProperty),
    Clip(ClipId, ClipProperty),
    Crossfade(ClipId, ClipId),
    Take(TakeId, TakeProperty),
    Note(EventId, NoteProperty),
    Cc(EventId, CcProperty),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MusicChangeKind {
    Added,
    Removed,
    Changed,
}

/// Half-open bounds on the song timeline. Pulses are present for MIDI material.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct MusicRange {
    pub time: Range<Time>,
    pub pulses: Option<Range<u64>>,
}

impl MusicRange {
    pub fn new(time: Range<Time>, pulses: Option<Range<u64>>) -> Self {
        Self { time, pulses }
    }

    fn midi(tempo: &TempoMap, pulses: Range<u64>) -> Self {
        // The session validates absolute clip/take ends. Every event is bounded by its container.
        let time = |pulse| tempo.time_at_pulse(pulse).expect("validated MIDI position");
        Self::new(time(pulses.start)..time(pulses.end), Some(pulses))
    }

    fn cover(&mut self, other: &Self) {
        cover(&mut self.time, &other.time);
        if let Some(other) = &other.pulses {
            match &mut self.pulses {
                Some(pulses) => cover(pulses, other),
                None => self.pulses = Some(other.clone()),
            }
        }
    }
}

/// The metadata part of a WAV fingerprint. The storage path is not a musical property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct WavFingerprint {
    pub byte_len: u64,
    pub modified: SystemTime,
    pub rate_hz: u32,
    pub channels: u16,
    pub total_frames: u64,
    pub format: PcmFormat,
}

impl From<&SourceInfo> for WavFingerprint {
    fn from(source: &SourceInfo) -> Self {
        Self {
            byte_len: source.byte_len(),
            modified: source.modified(),
            rate_hz: source.rate_hz(),
            channels: source.channels(),
            total_frames: source.total_frames(),
            format: source.format(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WavSource {
    pub media: MediaId,
    pub start: Time,
    pub fingerprint: WavFingerprint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipSource {
    Wav {
        source: WavSource,
        take: Option<TakeId>,
    },
    Midi,
}

/// The plug-in parameter a curve moves.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct AutomatedParameter {
    pub device: Arc<str>,
    pub parameter: Arc<PluginParameter>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MusicValue {
    Tempo(Arc<[TempoPoint]>),
    Meter(Arc<[MeterChange]>),
    Markers(MarkerTrack),
    Channel {
        name: Arc<str>,
        instrument: Option<Arc<str>>,
    },
    Clip {
        name: Arc<str>,
        source: ClipSource,
    },
    Name(Arc<str>),
    Output {
        target: ChannelId,
        name: Arc<str>,
    },
    Sidechain {
        /// The effect that listens.
        name: Arc<str>,
        source: Option<ChannelId>,
        /// Empty with a source when the song no longer has that channel.
        source_name: Option<Arc<str>>,
    },
    Instrument {
        name: Option<Arc<str>>,
        /// Only the settings of the same device changed.
        state_changed: bool,
    },
    Order(usize),
    Inserts(Arc<[Arc<str>]>),
    InsertOrder {
        name: Arc<str>,
        index: usize,
    },
    InsertBypass {
        name: Arc<str>,
        bypassed: bool,
    },
    InsertState {
        name: Arc<str>,
        updated: bool,
    },
    SendMode {
        target: Arc<str>,
        mode: SendMode,
    },
    Level(f32),
    Automation {
        enabled: bool,
        points: usize,
        /// The point at the first differing index, if present on this side.
        changed: Option<AutomationPoint>,
        /// Set exactly when the curve moves a plug-in parameter.
        plugin: Option<AutomatedParameter>,
    },
    Toggle(bool),
    TempoMode(AudioTempo),
    /// `None` when the file's tempo is unknown.
    FileTiming(Option<FileTiming>),
    /// Where the source range sits is carried by the position row, not by this value.
    Placement(AudioPlacement),
    /// The original a frozen track set aside, by an ID of its own.
    Frozen {
        source: ChannelId,
        instrument: bool,
    },
    /// Placement is carried by the side's track and absolute range.
    Position,
    ClipSource(ClipSource),
    Fade(Time),
    Layer(u64),
    Crossfade(Crossfade),
    TakeKind(TakeKind),
    WavTake {
        kind: TakeKind,
        source: WavSource,
        gain_db: f32,
    },
    WavSource(WavSource),
    MidiTake(MidiTake),
    /// The raw note is clip-relative; the side range gives its absolute extent.
    Note {
        clip: ClipId,
        note: MidiNote,
    },
    /// The side range covers this point's state until the next point on the same CC lane or clip end.
    Cc {
        clip: ClipId,
        point: MidiCc,
    },
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ChangeSide {
    pub track: Option<ChannelId>,
    pub range: Option<MusicRange>,
    pub value: MusicValue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MusicChange {
    key: MusicChangeKey,
    before: Option<ChangeSide>,
    after: Option<ChangeSide>,
    extra_tracks: Arc<[ChannelId]>,
}

impl MusicChange {
    pub const fn key(&self) -> MusicChangeKey {
        self.key
    }
    pub const fn before(&self) -> Option<&ChangeSide> {
        self.before.as_ref()
    }
    pub const fn after(&self) -> Option<&ChangeSide> {
        self.after.as_ref()
    }

    pub const fn kind(&self) -> MusicChangeKind {
        match (&self.before, &self.after) {
            (None, _) => MusicChangeKind::Added,
            (_, None) => MusicChangeKind::Removed,
            (Some(_), Some(_)) => MusicChangeKind::Changed,
        }
    }

    fn sides(&self) -> impl Iterator<Item = &ChangeSide> {
        self.before.iter().chain(&self.after)
    }

    /// Includes both endpoints of a track move and other affected routes for global mix rows.
    pub fn affected_tracks(&self) -> impl Iterator<Item = ChannelId> + '_ {
        self.before
            .iter()
            .filter_map(|side| side.track)
            .chain(
                self.after
                    .iter()
                    .filter_map(|side| side.track)
                    .filter(|track| {
                        Some(*track) != self.before.as_ref().and_then(|side| side.track)
                    }),
            )
            .chain(self.extra_tracks.iter().copied())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AffectedMusic {
    pub time: Option<Range<Time>>,
    pub tracks: BTreeSet<ChannelId>,
}

/// The bounding time interval and union of tracks for any selection of rows.
pub fn affected<'a>(changes: impl IntoIterator<Item = &'a MusicChange>) -> AffectedMusic {
    let mut result = AffectedMusic::default();
    for change in changes {
        result.tracks.extend(change.affected_tracks());
        for range in change.sides().filter_map(|side| side.range.as_ref()) {
            if !range.time.is_empty() {
                match &mut result.time {
                    Some(time) => cover(time, &range.time),
                    None => result.time = Some(range.time.clone()),
                }
            }
        }
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComparisonVersion {
    Working {
        origin: u64,
        revision: u64,
    },
    Checkpoint(CheckpointId),
    /// `revision` is the generation of this candidate within the request.
    Preview {
        request_id: Uuid,
        revision: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ComparisonSideKey {
    pub branch: BranchId,
    pub version: ComparisonVersion,
    /// Path and availability matter to rendering, even though they are not music edits.
    pub media: BTreeMap<MediaId, (SourceInfo, bool)>,
}

impl ComparisonSideKey {
    pub fn new(branch: BranchId, version: ComparisonVersion, song: &SongSnapshot) -> Self {
        Self {
            branch,
            version,
            media: song
                .media_sources()
                .iter()
                .map(|source| {
                    (
                        source.id(),
                        (source.fingerprint().clone(), source.is_offline()),
                    )
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComparisonMode {
    Context,
    Solo(ChannelId),
}

/// Identity of a rendered A/B result. Store sets canonically regardless of UI insertion order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ComparisonCacheKey {
    pub project_id: Uuid,
    pub before: ComparisonSideKey,
    pub after: ComparisonSideKey,
    pub range: MusicRange,
    pub tracks: BTreeSet<ChannelId>,
    pub rate_hz: u32,
    pub mode: ComparisonMode,
    pub checked: BTreeSet<MusicChangeKey>,
}

impl ComparisonCacheKey {
    pub fn new(
        project_id: Uuid,
        before: ComparisonSideKey,
        after: ComparisonSideKey,
        range: MusicRange,
        tracks: BTreeSet<ChannelId>,
        rate_hz: u32,
        mode: ComparisonMode,
    ) -> Self {
        Self {
            project_id,
            before,
            after,
            range,
            tracks,
            rate_hz,
            mode,
            checked: BTreeSet::new(),
        }
    }
}

fn cover<T: Copy + Ord>(range: &mut Range<T>, other: &Range<T>) {
    range.start = range.start.min(other.start);
    range.end = range.end.max(other.end);
}

#[derive(Default, Clone)]
struct Location {
    track: Option<ChannelId>,
    range: Option<MusicRange>,
}

impl Location {
    fn track(track: ChannelId, range: Option<MusicRange>) -> Self {
        Self {
            track: Some(track),
            range,
        }
    }

    fn time(track: ChannelId, time: Range<Time>) -> Self {
        Self::track(track, Some(MusicRange::new(time, None)))
    }

    fn midi(track: ChannelId, tempo: &TempoMap, pulses: Range<u64>) -> Self {
        Self::track(track, Some(MusicRange::midi(tempo, pulses)))
    }

    fn set(self, value: MusicValue) -> ChangeSide {
        ChangeSide {
            track: self.track,
            range: self.range,
            value,
        }
    }
}

struct Rows<'a> {
    rows: &'a mut Vec<MusicChange>,
    locations: [Location; 2],
    extra_tracks: Arc<[ChannelId]>,
}

impl<'a> Rows<'a> {
    fn new(rows: &'a mut Vec<MusicChange>, locations: [Location; 2]) -> Self {
        Self {
            rows,
            locations,
            extra_tracks: Arc::default(),
        }
    }

    fn row(&mut self, key: MusicChangeKey, values: [Option<MusicValue>; 2]) {
        let [before, after] = values;
        let before = before.map(|value| self.locations[0].clone().set(value));
        let after = after.map(|value| self.locations[1].clone().set(value));
        self.rows.push(MusicChange {
            key,
            before,
            after,
            extra_tracks: Arc::clone(&self.extra_tracks),
        });
    }

    fn property<T: PartialEq>(
        &mut self,
        key: MusicChangeKey,
        values: [T; 2],
        value: impl Fn(T) -> MusicValue,
    ) {
        if values[0] != values[1] {
            self.row(key, values.map(|property| Some(value(property))));
        }
    }

    fn level(&mut self, key: MusicChangeKey, values: [Option<f32>; 2]) {
        if values[0] != values[1] {
            self.row(key, values.map(|level| level.map(MusicValue::Level)));
        }
    }

    fn automation(
        &mut self,
        key: MusicChangeKey,
        envelopes: [Option<&Envelope>; 2],
        devices: [Option<&str>; 2],
    ) {
        let [before, after] = envelopes.map(|envelope| envelope.map_or(&[][..], Envelope::points));
        let changed_ix = if std::ptr::eq(before, after) {
            None
        } else {
            before
                .iter()
                .zip(after)
                .position(|(old, new)| old != new)
                .or_else(|| (before.len() != after.len()).then(|| before.len().min(after.len())))
        };
        let [before_enabled, after_enabled] =
            envelopes.map(|envelope| envelope.map(Envelope::enabled));
        let [before_parameter, after_parameter] =
            envelopes.map(|envelope| envelope.and_then(Envelope::parameter));
        if changed_ix.is_some()
            || before_enabled != after_enabled
            || before_parameter != after_parameter
        {
            self.row(
                key,
                std::array::from_fn(|ix| {
                    envelopes[ix].map(|envelope| MusicValue::Automation {
                        enabled: envelope.enabled(),
                        points: envelope.points().len(),
                        changed: changed_ix.and_then(|ix| envelope.points().get(ix).copied()),
                        plugin: envelope.parameter().map(|parameter| AutomatedParameter {
                            device: devices[ix].unwrap_or_default().into(),
                            parameter: Arc::clone(parameter),
                        }),
                    })
                }),
            );
        }
    }

    fn position(&mut self, key: MusicChangeKey, changed: bool) {
        if changed {
            self.row(
                key,
                [Some(MusicValue::Position), Some(MusicValue::Position)],
            );
        }
    }
}

fn pair<K: Copy + Eq + Hash, V>(
    before: impl IntoIterator<Item = (K, V)>,
    after: impl IntoIterator<Item = (K, V)>,
    mut visit: impl FnMut(K, [Option<V>; 2]),
) {
    let mut before: HashMap<_, _> = before.into_iter().collect();
    for (id, value) in after {
        visit(id, [before.remove(&id), Some(value)]);
    }
    for (id, value) in before {
        visit(id, [Some(value), None]);
    }
}

#[derive(Default)]
struct Playback {
    tracks: HashMap<ChannelId, MusicRange>,
    whole: Option<MusicRange>,
}

impl Playback {
    fn new(song: &SongSnapshot) -> Self {
        let mut result = Self::default();
        for clip in song.clips() {
            if let Some(range) = clip_range(clip) {
                match &mut result.whole {
                    Some(whole) => whole.cover(&range),
                    None => result.whole = Some(range.clone()),
                }
                result
                    .tracks
                    .entry(clip.channel())
                    .and_modify(|current| current.cover(&range))
                    .or_insert(range);
            }
        }
        result
    }

    fn channel(&self, id: ChannelId, whole_mix: bool) -> Location {
        Location::track(
            id,
            if whole_mix {
                self.whole.clone()
            } else {
                self.tracks.get(&id).cloned()
            },
        )
    }
}

/// Compares real project snapshots. Output is sorted by B's track order (then A-only tracks),
/// earliest affected absolute time, and typed object/property ID. Global tempo, time signatures,
/// markers, file timings and song options come first.
/// Parent placement and tempo changes are not repeated as edits of unchanged relative MIDI data,
/// nor as moves of audio that kept its anchor.
pub fn compare(before: &SongSnapshot, after: &SongSnapshot) -> Vec<MusicChange> {
    let songs = [before, after];
    let mut changes = Vec::new();
    compare_channels(songs, &mut changes);
    compare_clips(songs, &mut changes);
    compare_takes(songs, &mut changes);
    compare_crossfades(songs, &mut changes);
    compare_file_timings(songs, &mut changes);

    let mut track_order = HashMap::new();
    for track in [after, before].into_iter().flat_map(rows).map(Channel::id) {
        let next = track_order.len() + 1;
        track_order.entry(track).or_insert(next);
    }
    changes.sort_unstable_by_key(|change| {
        let track = change
            .after()
            .or(change.before())
            .and_then(|side| side.track);
        let time = change
            .sides()
            .filter_map(|side| side.range.as_ref())
            .map(|range| range.time.start)
            .min();
        (track.map_or(0, |id| track_order[&id]), time, change.key)
    });
    changes
}

/// The channels that are compared: those of the mixer, then the mastering stage.
fn rows(song: &SongSnapshot) -> impl Iterator<Item = &Channel> {
    song.channels().iter().chain(song.mastering())
}

fn compare_channels(songs: [&SongSnapshot; 2], changes: &mut Vec<MusicChange>) {
    let playback = songs.map(Playback::new);
    let routes: Arc<[_]> = songs
        .into_iter()
        .flat_map(SongSnapshot::channels)
        .map(Channel::id)
        .filter(|id| id.is_source())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let tempos = songs.map(SongSnapshot::tempo);
    if tempos[0].points() != tempos[1].points() {
        let locations = std::array::from_fn(|ix| {
            let song = songs[ix];
            let mut range = MusicRange::new(
                Time::ZERO..song.end_time(),
                playback[ix]
                    .whole
                    .as_ref()
                    .and_then(|range| range.pulses.clone()),
            );
            for take in song.midi_takes() {
                range.cover(&MusicRange::midi(song.tempo(), take.pulse_range()));
            }
            Location {
                track: None,
                range: Some(range),
            }
        });
        let mut out = Rows::new(changes, locations);
        out.extra_tracks = songs
            .into_iter()
            .flat_map(SongSnapshot::channels)
            .filter(|channel| channel.is_instrument())
            .map(Channel::id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        out.row(
            MusicChangeKey::Tempo,
            tempos.map(|tempo| Some(MusicValue::Tempo(tempo.points().into()))),
        );
    }
    compare_timing(songs, changes);

    fn indexed(song: &SongSnapshot) -> impl Iterator<Item = (ChannelId, (usize, &Channel))> {
        rows(song).enumerate().map(|(ix, ch)| (ch.id(), (ix, ch)))
    }
    let members = songs.map(|song| rows(song).map(Channel::id).collect::<BTreeSet<_>>());
    let ranks: [_; 2] = std::array::from_fn(|ix| {
        rows(songs[ix])
            .map(Channel::id)
            .filter(|id| members[1 - ix].contains(id))
            .enumerate()
            .map(|(rank, id)| (id, rank))
            .collect::<HashMap<_, _>>()
    });
    let [before, after] = songs.map(indexed);
    let solo_mode = songs.map(|song| song.channels().iter().any(|ch| song.solo(ch.id())));
    pair(before, after, |id, entries| {
        use ChannelProperty as P;
        let key = |property| MusicChangeKey::Channel(id, property);
        let master = matches!(id, ChannelId::Master | ChannelId::Mastering);
        let locations = playback.each_ref().map(|side| side.channel(id, master));
        let mut out = Rows::new(changes, locations);
        if master {
            out.extra_tracks = Arc::clone(&routes);
        } else if id.is_group() {
            out.extra_tracks = routes
                .iter()
                .copied()
                .filter(|&route| {
                    songs
                        .iter()
                        .any(|song| output_groups(song.channels(), route).any(|group| group == id))
                })
                .collect();
        }
        let [Some((old_ix, old)), Some((new_ix, new))] = entries else {
            out.row(
                key(P::Presence),
                entries.map(|entry| {
                    entry.map(|(_, channel)| MusicValue::Channel {
                        name: channel.shared_name(),
                        instrument: channel.instrument().map(Arc::from),
                    })
                }),
            );
            return;
        };
        if old.name() != new.name() {
            out.row(
                key(P::Name),
                [old, new].map(|ch| Some(MusicValue::Name(ch.shared_name()))),
            );
        }
        let channels = [old, new];
        if old.output() != new.output() {
            out.row(
                key(P::Output),
                std::array::from_fn(|ix| {
                    let target = channels[ix].output();
                    songs[ix]
                        .channels()
                        .iter()
                        .find(|channel| channel.id() == target)
                        .map(|channel| MusicValue::Output {
                            target,
                            name: channel.shared_name(),
                        })
                }),
            );
        }
        let devices = channels.map(Channel::instrument_device);
        let names = channels.map(Channel::instrument);
        let units = std::array::from_fn::<_, 2, _>(|ix| {
            devices[ix].and_then(|device| songs[ix].plugin_state(device))
        });
        let same_plugin = match units.map(|unit| unit.map(PluginState::key)) {
            [Some(old), Some(new)] => old.same_plugin(new),
            [old, new] => old == new,
        };
        let replaced = devices[0] != devices[1] || names[0] != names[1] || !same_plugin;
        let state_changed = !replaced
            && matches!(units, [Some(old), Some(new)]
                if (old.state(), old.own()) != (new.state(), new.own()));
        if replaced || state_changed {
            out.row(
                key(P::Instrument),
                std::array::from_fn(|ix| {
                    Some(MusicValue::Instrument {
                        name: names[ix].map(|name| match units[ix] {
                            Some(unit) => match unit.key() {
                                PluginKey::BuiltIn(_) => Arc::from(name),
                                PluginKey::AudioUnit { version, .. } => {
                                    Arc::from(format!("{name} (v{version})"))
                                }
                                PluginKey::Clap { version, .. }
                                | PluginKey::Vst3 { version, .. }
                                    if version.is_empty() =>
                                {
                                    Arc::from(name)
                                }
                                PluginKey::Clap { version, .. }
                                | PluginKey::Vst3 { version, .. } => {
                                    Arc::from(format!("{name} (v{version})"))
                                }
                            },
                            None => Arc::from(name),
                        }),
                        state_changed,
                    })
                }),
            );
        }
        let chains = [old.inserts(), new.inserts()];
        let name = |ix: usize, device| songs[ix].device_name(device).expect("snapshot insert name");
        let names_changed = !chains[0]
            .iter()
            .map(|&device| name(0, device))
            .eq(chains[1].iter().map(|&device| name(1, device)));
        if names_changed {
            out.row(
                key(P::Inserts),
                std::array::from_fn(|ix| {
                    Some(MusicValue::Inserts(
                        chains[ix]
                            .iter()
                            .map(|&device| Arc::from(name(ix, device)))
                            .collect(),
                    ))
                }),
            );
        }
        let rank = (chains[0] != chains[1]).then(|| {
            let device_sets = chains.map(|chain| chain.iter().copied().collect::<BTreeSet<_>>());
            std::array::from_fn::<_, 2, _>(|ix| {
                chains[ix]
                    .iter()
                    .copied()
                    .filter(|id| device_sets[1 - ix].contains(id))
                    .enumerate()
                    .map(|(rank, id)| (id, rank))
                    .collect::<HashMap<_, _>>()
            })
        });
        let [old_order, new_order] =
            chains.map(|chain| chain.iter().copied().enumerate().map(|(ix, id)| (id, ix)));
        pair(old_order, new_order, |device, positions| {
            let reordered = rank
                .as_ref()
                .is_some_and(|rank| rank[0].get(&device) != rank[1].get(&device))
                && positions[0] != positions[1];
            if reordered || (!names_changed && (positions[0].is_none() || positions[1].is_none())) {
                out.row(
                    key(P::InsertOrder(device)),
                    std::array::from_fn(|ix| {
                        positions[ix].map(|index| MusicValue::InsertOrder {
                            name: Arc::from(name(ix, device)),
                            index,
                        })
                    }),
                );
            }
            if positions.iter().any(Option::is_none) {
                return;
            }
            let bypassed = songs.map(|song| song.bypassed(id, device));
            if bypassed[0] != bypassed[1] {
                out.row(
                    key(P::InsertBypass(device)),
                    std::array::from_fn(|ix| {
                        Some(MusicValue::InsertBypass {
                            name: Arc::from(name(ix, device)),
                            bypassed: bypassed[ix],
                        })
                    }),
                );
            }
            let states = songs.map(|song| {
                song.plugin_state(device)
                    .map(|unit| (unit.state(), unit.own()))
            });
            if states[0] != states[1] {
                out.row(
                    key(P::InsertState(device)),
                    std::array::from_fn(|ix| {
                        Some(MusicValue::InsertState {
                            name: Arc::from(name(ix, device)),
                            updated: ix == 1,
                        })
                    }),
                );
            }
            let sidechains =
                songs.map(|song| song.plugin_state(device).and_then(PluginState::sidechain));
            if sidechains[0] != sidechains[1] {
                out.row(
                    key(P::Sidechain(device)),
                    std::array::from_fn(|ix| {
                        let source = sidechains[ix];
                        let source_name = songs[ix]
                            .channels()
                            .iter()
                            .find(|channel| Some(channel.id()) == source)
                            .map(Channel::shared_name);
                        Some(MusicValue::Sidechain {
                            name: Arc::from(name(ix, device)),
                            source,
                            source_name,
                        })
                    }),
                );
            }
        });
        if old_ix != new_ix && ranks[0][&id] != ranks[1][&id] {
            out.row(
                key(P::Order),
                [old_ix, new_ix].map(|ix| Some(MusicValue::Order(ix))),
            );
        }
        if id == ChannelId::Mastering {
            out.property(
                key(P::Active),
                songs.map(SongSnapshot::mastering_on),
                MusicValue::Toggle,
            );
            let target = Param::MasteringTarget;
            out.level(key(P::Value(target)), songs.map(|song| song.value(target)));
        }
        for param in [Param::Gain(id), Param::Pan(id)] {
            out.level(key(P::Value(param)), songs.map(|song| song.value(param)));
            if id.is_source() || id.is_group() {
                out.automation(
                    key(P::Automation(param)),
                    songs.map(|song| song.envelope(param)),
                    [None; 2],
                );
            }
        }
        let curves: BTreeSet<_> = channels
            .iter()
            .flat_map(|channel| channel.plugins())
            .flat_map(|device| {
                songs.into_iter().flat_map(move |song| {
                    song.device_curves(device)
                        .map(move |(address, _)| (device, address))
                })
            })
            .collect();
        for (device, address) in curves {
            let param = Param::Plugin { device, address };
            out.automation(
                key(P::Automation(param)),
                songs.map(|song| song.envelope(param)),
                songs.map(|song| song.device_name(DeviceId::Plugin(device))),
            );
        }
        pair(
            old.sends().iter().copied(),
            new.sends().iter().copied(),
            |target, _| {
                for param in [Param::Send(id, target), Param::SendPan(id, target)] {
                    out.level(key(P::Value(param)), songs.map(|song| song.value(param)));
                }
                let modes = songs.map(|song| song.send_mode(id, target));
                if modes[0] != modes[1] {
                    out.row(
                        key(P::SendMode(target)),
                        std::array::from_fn(|ix| {
                            modes[ix].and_then(|mode| {
                                songs[ix]
                                    .channels()
                                    .iter()
                                    .find(|channel| channel.id() == target)
                                    .map(|channel| MusicValue::SendMode {
                                        target: channel.shared_name(),
                                        mode,
                                    })
                            })
                        }),
                    );
                }
            },
        );
        let mut muted = songs.map(|song| song.muted(id));
        let in_muted_group =
            |song: &SongSnapshot| output_groups(song.channels(), id).any(|group| song.muted(group));
        if muted == [false; 2] && songs.iter().all(|song| in_muted_group(song)) {
            muted = songs.map(|song| !song.opened_by_hand(id));
        }
        out.property(key(P::Mute), muted, MusicValue::Toggle);
        out.property(
            key(P::PlayOverlaps),
            channels.map(Channel::play_overlaps),
            MusicValue::Toggle,
        );
        out.property(
            key(P::TempoMode),
            channels.map(Channel::tempo_mode),
            MusicValue::TempoMode,
        );
        let solo = songs.map(|song| song.solo(id));
        if solo[0] != solo[1] {
            if solo_mode[0] != solo_mode[1] {
                out.locations = playback.each_ref().map(|side| side.channel(id, true));
                out.extra_tracks = routes
                    .iter()
                    .copied()
                    .filter(|track| *track != id)
                    .collect();
            }
            out.property(key(P::Solo), solo, MusicValue::Toggle);
        }
        let frozen = songs.map(|song| song.frozen().get(&id));
        let same = match frozen {
            [Some(old), Some(new)] => new.same_original(old, tempos[1]),
            [old, new] => old.is_none() && new.is_none(),
        };
        if !same {
            out.row(
                key(P::Frozen),
                frozen.map(|frozen| {
                    frozen.map(|frozen| MusicValue::Frozen {
                        source: frozen.archive,
                        instrument: frozen.is_instrument(),
                    })
                }),
            );
        }
        out.property(
            key(P::SoloSafe),
            songs.map(|song| song.solo_safe(id)),
            MusicValue::Toggle,
        );
    });
}

/// The time signature and marker columns and the song's audio option. Each column side's range is
/// empty and marks the first place the columns differ, so it can be revealed without adding to
/// what has to be heard.
fn compare_timing(songs: [&SongSnapshot; 2], changes: &mut Vec<MusicChange>) {
    Rows::new(changes, Default::default()).property(
        MusicChangeKey::StretchNewTracks,
        songs.map(SongSnapshot::stretch_new_tracks),
        MusicValue::Toggle,
    );

    let tempos = songs.map(SongSnapshot::tempo);
    let meters = tempos.map(TempoMap::meters);
    if meters[0] != meters[1] {
        let ix = first_difference(meters);
        let locations = std::array::from_fn(|side| {
            // A bar number is placed by each side's own earlier time signatures.
            let pulse = meters
                .iter()
                .filter_map(|column| column.get(ix))
                .map(|meter| meter.bar())
                .min()
                .and_then(|bar| tempos[side].bar_start(bar).ok());
            let range = pulse.and_then(|pulse| {
                let time = tempos[side].time_at_pulse(pulse).ok()?;
                Some(MusicRange::new(time..time, Some(pulse..pulse)))
            });
            Location { track: None, range }
        });
        Rows::new(changes, locations).row(
            MusicChangeKey::Meter,
            meters.map(|column| Some(MusicValue::Meter(column.into()))),
        );
    }

    let markers = songs.map(SongSnapshot::markers);
    if markers[0] != markers[1] {
        // Another time base changes the whole column, even where every position reads alike.
        let ix = if markers[0].base() == markers[1].base() {
            first_difference(markers.map(MarkerTrack::items))
        } else {
            0
        };
        let locations = std::array::from_fn(|side| {
            let position = markers
                .iter()
                .filter_map(|track| {
                    let at = track.items().get(ix)?.at();
                    match track.base() {
                        MarkerBase::Musical => {
                            let time = tempos[side].time_at_pulse(at).ok()?;
                            Some((time, Some(at)))
                        }
                        MarkerBase::Seconds => Some((Time::from_ticks(at), None)),
                    }
                })
                .min_by_key(|&(time, _)| time);
            let range = position
                .map(|(time, pulse)| MusicRange::new(time..time, pulse.map(|pulse| pulse..pulse)));
            Location { track: None, range }
        });
        Rows::new(changes, locations).row(
            MusicChangeKey::Markers,
            markers.map(|track| Some(MusicValue::Markers(track.clone()))),
        );
    }
}

fn first_difference<T: PartialEq>([before, after]: [&[T]; 2]) -> usize {
    before
        .iter()
        .zip(after)
        .position(|(old, new)| old != new)
        .unwrap_or_else(|| before.len().min(after.len()))
}

fn clip_range(clip: &Clip) -> Option<MusicRange> {
    clip.time_range()
        .map(|time| MusicRange::new(time, clip.pulse_range()))
}

/// Whether audio was moved on the timeline. Its seconds also change when the tempo map does,
/// which is no move, so anchors of one kind are compared as written. A change of the track's
/// tempo mode rewrites the anchor in another kind; then only a different start is a move.
fn audio_moved(placements: [&AudioPlacement; 2], starts: [Time; 2]) -> bool {
    let [old, new] = placements.map(AudioPlacement::anchor);
    if std::mem::discriminant::<AudioAnchor>(old) == std::mem::discriminant(new) {
        old != new
    } else {
        starts[0] != starts[1]
    }
}

/// The source range, manual speed and own clock of a placement, without its position.
fn same_audio(a: &AudioPlacement, b: &AudioPlacement) -> bool {
    a.source() == b.source() && a.speed_ppm() == b.speed_ppm() && a.take_timing() == b.take_timing()
}

fn clip_moved(old: &Clip, new: &Clip) -> bool {
    if old.channel() != new.channel() {
        return true;
    }
    match (old.placement(), new.placement()) {
        (Some(a), Some(b)) => audio_moved(
            [a, b],
            [old, new].map(|clip| clip.time_range().expect("WAV clip").start),
        ),
        _ => old.pulse_range() != new.pulse_range(),
    }
}

/// Whether two sources are other audio. Where the source starts belongs to the placement.
fn other_audio(a: WavSource, b: WavSource) -> bool {
    (a.media, a.fingerprint) != (b.media, b.fingerprint)
}

fn media_source(song: &SongSnapshot, media: MediaId) -> Option<&MediaSource> {
    let sources = song.media_sources();
    let ix = sources.binary_search_by_key(&media, MediaSource::id).ok()?;
    Some(&sources[ix])
}

fn wav_source(song: &SongSnapshot, media: MediaId, start: Time) -> WavSource {
    WavSource {
        media,
        start,
        fingerprint: media_source(song, media)
            .expect("referenced WAV source")
            .fingerprint()
            .into(),
    }
}

/// The clock of each source both versions have. A source only one has arrives with its clips
/// and takes.
fn compare_file_timings(songs: [&SongSnapshot; 2], changes: &mut Vec<MusicChange>) {
    for source in songs[1].media_sources() {
        let media = source.id();
        let Some(old) = media_source(songs[0], media) else {
            continue;
        };
        let timings = [old.file_timing(), source.file_timing()];
        if timings[0] == timings[1] {
            continue;
        }
        let mut tracks = BTreeSet::new();
        let locations = songs.map(|song| {
            let mut range: Option<MusicRange> = None;
            let clips = song
                .clips()
                .iter()
                .filter(|clip| matches!(clip.material(), Material::Wav(used) if *used == media))
                .filter_map(|clip| Some((clip.channel(), clip.time_range()?)));
            for (track, time) in clips {
                tracks.insert(track);
                match &mut range {
                    Some(range) => cover(&mut range.time, &time),
                    None => range = Some(MusicRange::new(time, None)),
                }
            }
            tracks.extend(
                song.takes()
                    .iter()
                    .filter(|take| take.media() == media)
                    .map(Take::track),
            );
            Location { track: None, range }
        });
        let mut out = Rows::new(changes, locations);
        out.extra_tracks = tracks.into_iter().collect();
        out.row(
            MusicChangeKey::FileTiming(media),
            timings.map(|timing| Some(MusicValue::FileTiming(timing.cloned()))),
        );
    }
}

fn clip_source(song: &SongSnapshot, clip: &Clip) -> ClipSource {
    match clip.material() {
        Material::Wav(media) => ClipSource::Wav {
            source: wav_source(
                song,
                *media,
                clip.source_time_range().expect("WAV clip").start,
            ),
            take: clip.take_id(),
        },
        Material::Midi(_) => ClipSource::Midi,
        Material::Audio(_) | Material::DemoMidi(_) => unreachable!("project clip"),
    }
}

fn compare_clips(songs: [&SongSnapshot; 2], rows: &mut Vec<MusicChange>) {
    let [before, after] = songs.map(|song| {
        song.clips()
            .iter()
            .filter(|clip| clip.time_range().is_some())
            .map(|clip| (clip.id(), clip.as_ref()))
    });
    let mut events = [Events::default(), Events::default()];
    pair(before, after, |id, clips| {
        use ClipProperty as P;
        let key = |property| MusicChangeKey::Clip(id, property);
        let locations = clips.map(|clip| {
            clip.map_or_else(Location::default, |clip| {
                Location::track(clip.channel(), clip_range(clip))
            })
        });
        let mut out = Rows::new(rows, locations);
        let sources: [_; 2] =
            std::array::from_fn(|ix| clips[ix].map(|clip| clip_source(songs[ix], clip)));
        let phrases = clips.map(|clip| {
            clip.and_then(|clip| match clip.material() {
                Material::Midi(phrase) => Some((clip, phrase.as_ref())),
                _ => None,
            })
        });
        // A clip move or tempo change can share the unedited phrase.
        if !matches!(phrases, [Some((_, old)), Some((_, new))] if std::ptr::eq(old, new)) {
            for (events, phrase) in events.iter_mut().zip(phrases) {
                if let Some((clip, phrase)) = phrase {
                    events.extend(clip, phrase);
                }
            }
        }
        let [Some(old), Some(new)] = clips else {
            out.row(
                key(P::Presence),
                std::array::from_fn(|ix| {
                    let (clip, source) = (clips[ix]?, sources[ix]?);
                    Some(MusicValue::Clip {
                        name: clip.shared_name(),
                        source,
                    })
                }),
            );
            return;
        };
        if old.name() != new.name() {
            out.row(
                key(P::Name),
                [old, new].map(|clip| Some(MusicValue::Name(clip.shared_name()))),
            );
        }
        out.position(key(P::Position), clip_moved(old, new));
        let sources = sources.map(|source| source.expect("present clip"));
        let replaced = match sources {
            [
                ClipSource::Wav {
                    source: a,
                    take: old_take,
                },
                ClipSource::Wav {
                    source: b,
                    take: new_take,
                },
            ] => other_audio(a, b) || old_take != new_take,
            [a, b] => a != b,
        };
        if replaced {
            out.row(
                key(P::Source),
                sources.map(|source| Some(MusicValue::ClipSource(source))),
            );
        }
        if let [Some(a), Some(b)] = [old.placement(), new.placement()]
            && !same_audio(a, b)
        {
            out.row(
                key(P::Placement),
                [a, b].map(|placement| Some(MusicValue::Placement(placement.clone()))),
            );
        }
        out.property(key(P::Mute), [old.muted(), new.muted()], MusicValue::Toggle);
        out.property(key(P::Layer), [old.layer(), new.layer()], MusicValue::Layer);
        if old.param() == new.param() {
            out.level(
                key(P::Value(old.param())),
                songs.map(|song| song.value(old.param())),
            );
        }
        let [Some(old_fades), Some(new_fades)] = [old.fades(), new.fades()] else {
            return;
        };
        for (entry, lengths) in [
            (true, [old_fades.0, new_fades.0]),
            (false, [old_fades.1, new_fades.1]),
        ] {
            if lengths[0] == lengths[1] {
                continue;
            }
            let locations = std::array::from_fn(|ix| {
                let clip = [old, new][ix];
                let time = clip.time_range().expect("WAV clip");
                let length = lengths[ix].ticks();
                let range = if entry {
                    time.start..Time::from_ticks(time.start.ticks() + length)
                } else {
                    Time::from_ticks(time.end.ticks() - length)..time.end
                };
                Location::time(clip.channel(), range)
            });
            Rows::new(rows, locations).property(
                key(if entry { P::FadeIn } else { P::FadeOut }),
                lengths,
                MusicValue::Fade,
            );
        }
    });
    compare_events(songs.map(SongSnapshot::tempo), events, rows);
}

#[derive(Clone, Copy)]
struct Event<'a, T> {
    clip: &'a Clip,
    event: T,
    start: u64,
    end: u64,
}

impl<T: PartialEq> Event<'_, T> {
    fn same_value(self, other: Self) -> bool {
        self.clip.id() == other.clip.id() && self.event == other.event
    }

    fn location(&self, tempo: &TempoMap) -> Location {
        Location::midi(self.clip.channel(), tempo, self.start..self.end)
    }
}

#[derive(Default)]
struct Events<'a> {
    notes: Vec<(EventId, Event<'a, MidiNote>)>,
    cc: Vec<(EventId, Event<'a, MidiCc>)>,
}

impl<'a> Events<'a> {
    fn extend(&mut self, clip: &'a Clip, phrase: &MidiPhrase) {
        let pulses = clip.pulse_range().expect("MIDI clip");
        self.notes.extend(phrase.notes().iter().map(|&event| {
            let start = pulses.start + event.start_pulse;
            (
                event.id,
                Event {
                    clip,
                    event,
                    start,
                    end: start + event.duration_pulses,
                },
            )
        }));
        // Each CC's state lasts until the next point for its channel/controller or clip end.
        let mut next = HashMap::new();
        self.cc.extend(phrase.cc().iter().rev().map(|&event| {
            let start = pulses.start + event.pulse;
            let end = next
                .insert((event.channel, event.controller), start)
                .unwrap_or(pulses.end);
            (
                event.id,
                Event {
                    clip,
                    event,
                    start,
                    end,
                },
            )
        }));
    }
}

fn event_rows<'a, T: Copy + PartialEq>(
    rows: &'a mut Vec<MusicChange>,
    tempos: [&TempoMap; 2],
    events: [Option<Event<'_, T>>; 2],
) -> Rows<'a> {
    Rows::new(
        rows,
        std::array::from_fn(|ix| {
            events[ix].map_or_else(Location::default, |event| event.location(tempos[ix]))
        }),
    )
}

fn compare_events(
    tempos: [&TempoMap; 2],
    [before, after]: [Events<'_>; 2],
    rows: &mut Vec<MusicChange>,
) {
    pair(before.notes, after.notes, |id, events| {
        use NoteProperty as P;
        if matches!(events, [Some(old), Some(new)] if old.same_value(new)) {
            return;
        }
        let mut out = event_rows(rows, tempos, events);
        let values = || {
            events.map(|event| {
                event.map(|event| MusicValue::Note {
                    clip: event.clip.id(),
                    note: event.event,
                })
            })
        };
        let [Some(old), Some(new)] = events else {
            out.row(MusicChangeKey::Note(id, P::Presence), values());
            return;
        };
        let (a, b) = (old.event, new.event);
        for (property, changed) in [
            (
                P::Position,
                old.clip.id() != new.clip.id() || a.start_pulse != b.start_pulse,
            ),
            (P::Duration, a.duration_pulses != b.duration_pulses),
            (P::Channel, a.channel != b.channel),
            (P::Pitch, a.pitch != b.pitch),
            (P::Velocity, a.velocity != b.velocity),
        ] {
            if changed {
                out.row(MusicChangeKey::Note(id, property), values());
            }
        }
    });
    pair(before.cc, after.cc, |id, events| {
        use CcProperty as P;
        if matches!(events, [Some(old), Some(new)] if old.same_value(new)) {
            return;
        }
        let mut out = event_rows(rows, tempos, events);
        let values = || {
            events.map(|event| {
                event.map(|event| MusicValue::Cc {
                    clip: event.clip.id(),
                    point: event.event,
                })
            })
        };
        let [Some(old), Some(new)] = events else {
            out.row(MusicChangeKey::Cc(id, P::Presence), values());
            return;
        };
        let (a, b) = (old.event, new.event);
        for (property, changed) in [
            (
                P::Position,
                old.clip.id() != new.clip.id() || a.pulse != b.pulse,
            ),
            (P::Channel, a.channel != b.channel),
            (P::Controller, a.controller != b.controller),
            (P::Value, a.value != b.value),
        ] {
            if changed {
                out.row(MusicChangeKey::Cc(id, property), values());
            }
        }
    });
}

#[derive(Clone, Copy)]
enum TakeRef<'a> {
    Wav(&'a Take),
    Midi(&'a MidiTake),
}

impl TakeRef<'_> {
    fn location(self, tempo: &TempoMap) -> Location {
        match self {
            Self::Wav(take) => Location::time(take.track(), take.time_range()),
            Self::Midi(take) => Location::midi(take.track(), tempo, take.pulse_range()),
        }
    }

    fn value(self, song: &SongSnapshot) -> MusicValue {
        match self {
            Self::Wav(take) => MusicValue::WavTake {
                kind: take.kind(),
                source: wav_source(song, take.media(), take.placement().source().start),
                gain_db: take.gain_db(),
            },
            Self::Midi(take) => MusicValue::MidiTake(take.clone()),
        }
    }
}

fn compare_takes(songs: [&SongSnapshot; 2], rows: &mut Vec<MusicChange>) {
    let [before, after] = songs.map(|song| {
        song.takes()
            .iter()
            .map(|take| (take.id(), TakeRef::Wav(take)))
            .chain(
                song.midi_takes()
                    .iter()
                    .map(|take| (take.id(), TakeRef::Midi(take))),
            )
    });
    pair(before, after, |id, takes| {
        use TakeProperty as P;
        let key = |property| MusicChangeKey::Take(id, property);
        let values = || std::array::from_fn(|ix| takes[ix].map(|take| take.value(songs[ix])));
        let mut out = Rows::new(
            rows,
            std::array::from_fn(|ix| {
                takes[ix].map_or_else(Location::default, |take| take.location(songs[ix].tempo()))
            }),
        );
        match takes {
            [Some(TakeRef::Wav(old)), Some(TakeRef::Wav(new))] => {
                let placements = [old.placement(), new.placement()];
                out.position(
                    key(P::Position),
                    old.track() != new.track()
                        || audio_moved(placements, [old, new].map(|take| take.time_range().start)),
                );
                out.property(key(P::Kind), [old.kind(), new.kind()], MusicValue::TakeKind);
                let sources = [
                    wav_source(songs[0], old.media(), placements[0].source().start),
                    wav_source(songs[1], new.media(), placements[1].source().start),
                ];
                if other_audio(sources[0], sources[1]) {
                    out.row(
                        key(P::Source),
                        sources.map(|source| Some(MusicValue::WavSource(source))),
                    );
                }
                if !same_audio(placements[0], placements[1]) {
                    out.row(
                        key(P::Placement),
                        placements.map(|placement| Some(MusicValue::Placement(placement.clone()))),
                    );
                }
                out.property(
                    key(P::Gain),
                    [old.gain_db(), new.gain_db()],
                    MusicValue::Level,
                );
            }
            [Some(TakeRef::Midi(old)), Some(TakeRef::Midi(new))] => {
                out.position(
                    key(P::Position),
                    old.track() != new.track() || old.pulse_range() != new.pulse_range(),
                );
                out.property(key(P::Kind), [old.kind(), new.kind()], MusicValue::TakeKind);
                if old.clips() != new.clips() {
                    out.row(key(P::Source), values());
                }
            }
            [Some(_), Some(_)] => out.row(key(P::Source), values()),
            _ => out.row(key(P::Presence), values()),
        }
    });
}

fn compare_crossfades(songs: [&SongSnapshot; 2], rows: &mut Vec<MusicChange>) {
    let [before, after] = songs.map(|song| {
        song.crossfades()
            .iter()
            .map(|fade| ((fade.left, fade.right), *fade))
    });
    pair(before, after, |(left, right), fades| {
        if fades[0] == fades[1] {
            return;
        }
        let locations = std::array::from_fn(|ix| {
            fades[ix].map_or_else(Location::default, |fade| {
                let clips = songs[ix].clips();
                let left_ix = clips
                    .binary_search_by_key(&left, |clip| clip.id())
                    .expect("left clip of crossfade");
                let clip = &clips[left_ix];
                let boundary = clip
                    .time_range()
                    .expect("WAV clip of crossfade")
                    .end
                    .ticks();
                Location::time(
                    clip.channel(),
                    Time::from_ticks(boundary - fade.before_ticks)
                        ..Time::from_ticks(boundary + fade.after_ticks),
                )
            })
        });
        Rows::new(rows, locations).row(
            MusicChangeKey::Crossfade(left, right),
            fades.map(|fade| fade.map(MusicValue::Crossfade)),
        );
    });
}

#[cfg(test)]
mod tests;
