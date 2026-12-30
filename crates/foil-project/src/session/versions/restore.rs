//! Brings chosen differences from another version into the working copy.
//!
//! Every row of [`music::compare`] is an independent choice. A choice that cannot stand on its own
//! is reported with the rows it needs; nothing is added to the user's selection on their behalf.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::*;
use crate::{
    review::music::{
        self, CcProperty, ChannelProperty, ClipProperty, MusicChange, MusicChangeKey as Key,
        NoteProperty, TakeProperty,
    },
    session::{
        midi::{EventId, MidiCc, MidiNote, MidiTake},
        routing::{self, MAX_FX_RETURNS, MAX_GROUPS, PluginState, RouteKind},
        timing::{AudioPlacement, MarkerBase},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreSource {
    Checkpoint(CheckpointId),
    /// The working copy of an inactive branch.
    Branch(BranchId),
}

/// Rows chosen from the comparison of `source` with one revision of the working copy.
#[derive(Debug, Clone)]
pub struct ChangeSelection {
    pub(super) origin: u64,
    pub(super) revision: u64,
    pub(super) source: RestoreSource,
    pub(super) changes: BTreeSet<Key>,
}

impl ChangeSelection {
    pub fn new(session: &Session, source: RestoreSource, changes: BTreeSet<Key>) -> Self {
        Self {
            origin: session.origin,
            revision: session.revision,
            source,
            changes,
        }
    }
}

/// Why a selection cannot be restored as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RestoreReason {
    /// Clips or takes need this track.
    Track(ChannelId),
    /// Sends need this FX return.
    Return(ChannelId),
    /// Channels play into this group.
    Group(ChannelId),
    /// Effects listen to this channel.
    Sidechain(ChannelId),
    /// The insert chain of this channel changes as a whole, with the automation of its plug-ins.
    Inserts(ChannelId),
    /// The instrument of this track changes with its automation.
    Instrument(ChannelId),
    /// A send is connected or disconnected with its level, pan and mode.
    Send(ChannelId, ChannelId),
    /// Notes or controllers need this clip.
    Clip(ClipId),
    /// The clip would return without all of its notes and controllers.
    ClipContents(ClipId),
    /// This track is frozen in one version only, or differently, so all it plays changes at once.
    Frozen(ChannelId),
    /// Restoring only the placement or only the source would shift the audio in this clip.
    ClipAlignment(ClipId),
    TakeAlignment(TakeId),
    ClipOverlap(ClipId, ClipId),
    /// Too much overlapping audio would have to play at once on this track.
    TooManyLayers(ChannelId),
    /// The clip's audio would have to be stretched too far.
    StretchRange(ClipId),
    /// The clip would extend beyond its media.
    ClipSource(ClipId),
    /// Notes would leave the clip, or two controller values would share a position.
    ClipEvents(ClipId),
    /// A clip needs this take, or the take would no longer cover it.
    Take(TakeId),
    /// The fades no longer fit the edges of these clips.
    Fades(ClipId, ClipId),
    /// The same media was relinked to a different file.
    Media(MediaId),
    TrackLimit,
    ReturnLimit,
    GroupLimit,
    /// Audio would feed back into the channel it came from.
    RoutingCycle,
    /// A position would exceed the supported time range.
    TimeRange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RestoreIssue {
    pub reason: RestoreReason,
    /// Unselected rows involved in the problem. Empty when no selection can resolve it.
    pub changes: BTreeSet<Key>,
    /// Selected rows involved in the problem.
    pub selected: BTreeSet<Key>,
}

/// Returns `working` with only the `picked` rows taken from `source`.
pub(super) fn merge(
    source: &SongSnapshot,
    working: &SongSnapshot,
    picked: &BTreeSet<Key>,
) -> Result<SongSnapshot, VersionError> {
    let changed: HashSet<_> = music::compare(source, working)
        .iter()
        .map(MusicChange::key)
        .collect();
    if !picked.iter().all(|key| changed.contains(key)) {
        return Err(VersionError::Stale);
    }
    merge_rows(source, working, &changed, picked)
}

/// Like [`merge`], for `picked` rows known to be among the `changed` ones.
pub(super) fn merge_rows(
    source: &SongSnapshot,
    working: &SongSnapshot,
    changed: &HashSet<Key>,
    picked: &BTreeSet<Key>,
) -> Result<SongSnapshot, VersionError> {
    let mut merge = Merge {
        source: &source.0,
        working: &working.0,
        picked,
        changed,
        issues: BTreeMap::new(),
        song: Song::clone(&working.0),
    };
    merge.song.counters = source.0.counters.max(working.0.counters);
    merge.timing();
    merge.frozen();
    merge.channels();
    merge.takes();
    merge.clips();
    merge.crossfades();
    merge.media();
    merge.reproject();
    merge.check_arrangement();
    merge.finish()
}

struct Merge<'a> {
    source: &'a Song,
    working: &'a Song,
    picked: &'a BTreeSet<Key>,
    changed: &'a HashSet<Key>,
    issues: BTreeMap<RestoreReason, Involved>,
    song: Song,
}

#[derive(Default)]
struct Involved {
    open: BTreeSet<Key>,
    picked: BTreeSet<Key>,
}

impl Merge<'_> {
    fn has(&self, key: Key) -> bool {
        self.picked.contains(&key)
    }

    fn open(&self, key: Key) -> bool {
        self.changed.contains(&key) && !self.has(key)
    }

    fn blame(&mut self, reason: RestoreReason, involved: impl IntoIterator<Item = Key>) {
        let issue = self.issues.entry(reason).or_default();
        for key in involved {
            if self.picked.contains(&key) {
                issue.picked.insert(key);
            } else if self.changed.contains(&key) {
                issue.open.insert(key);
            }
        }
    }

    /// Reports a problem that no further selection can solve, with the picked rows behind it.
    fn refuse(&mut self, reason: RestoreReason, involved: impl Fn(&Key) -> bool) {
        let picked = self.picked;
        self.blame(reason, picked.iter().copied().filter(involved));
    }

    /// Reports a problem only if some of these rows were left out.
    fn require(&mut self, reason: RestoreReason, rows: &[Key]) {
        if rows.iter().any(|&key| self.open(key)) {
            self.blame(reason, rows.iter().copied());
        }
    }

    fn together(&mut self, reason: RestoreReason, rows: &[Key]) {
        if rows.iter().any(|&key| self.has(key)) {
            self.require(reason, rows);
        }
    }

    /// Tempo, time signatures, markers and the new track setting are independent columns of
    /// the song.
    fn timing(&mut self) {
        let (source, working) = (self.source, self.working);
        let pick = |key| if self.has(key) { source } else { working };
        let (tempo, meter) = (&pick(Key::Tempo).tempo, &pick(Key::Meter).tempo);
        if self.has(Key::Markers) {
            self.song.markers = source.markers.clone();
        }
        if self.has(Key::StretchNewTracks) {
            self.song.stretch_new_tracks = source.stretch_new_tracks;
        }
        if tempo == meter {
            self.song.tempo = tempo.clone();
            return;
        }
        match TempoMap::new(tempo.points().to_vec(), meter.meters().to_vec()) {
            Ok(map) => self.song.tempo = map,
            Err(_) => self.blame(RestoreReason::TimeRange, [Key::Tempo, Key::Meter]),
        }
    }

    fn media_source(&self, id: MediaId) -> Option<&MediaSource> {
        // The working copy knows the latest location of media shared by both versions.
        find(&self.working.media, id, MediaSource::id)
            .or_else(|| find(&self.source.media, id, MediaSource::id))
    }

    /// Two versions can only refer to one file for a media ID.
    fn check_relinked(&mut self, before: MediaId, after: MediaId, row: Key) {
        let file = |song: &Song| {
            find(&song.media, before, MediaSource::id)
                .map(|media| music::WavFingerprint::from(media.fingerprint()))
        };
        if before == after && file(self.source) != file(self.working) {
            self.refuse(RestoreReason::Media(before), |&key| key == row);
        }
    }

    fn curve_rows(&self, channel: ChannelId, device: DeviceId) -> Vec<Key> {
        let DeviceId::Plugin(device) = device else {
            return Vec::new();
        };
        [self.source, self.working]
            .into_iter()
            .flat_map(|song| song.mix.device_curves(device))
            .map(|(address, _)| {
                let param = Param::Plugin { device, address };
                Key::Channel(channel, ChannelProperty::Automation(param))
            })
            .collect()
    }

    /// Everything that changes when either version's insert chain replaces the other.
    fn insert_rows(&self, id: ChannelId, old: &Channel, new: &Channel) -> Vec<Key> {
        let order = new.inserts.iter().chain(old.inserts.iter());
        std::iter::once(ChannelProperty::Inserts)
            .chain(order.map(|&device| ChannelProperty::InsertOrder(device)))
            .map(|property| Key::Channel(id, property))
            .chain(
                one_sided(&new.inserts, &old.inserts)
                    .flat_map(|device| self.curve_rows(id, device)),
            )
            .collect()
    }

    fn instrument_rows(&self, id: ChannelId, old: &Channel, new: &Channel) -> Vec<Key> {
        std::iter::once(Key::Channel(id, ChannelProperty::Instrument))
            .chain(
                [old, new]
                    .into_iter()
                    .filter_map(Channel::instrument_device)
                    .flat_map(|device| self.curve_rows(id, device)),
            )
            .collect()
    }

    /// What a frozen track plays, and what its original did, only fit together as a whole.
    fn frozen(&mut self) {
        for id in refrozen([self.source, self.working]) {
            let rows = content_rows([self.source, self.working], id, self.changed);
            self.together(RestoreReason::Frozen(id), &rows);
        }
    }

    fn channels(&mut self) {
        use ChannelProperty as P;

        if !self
            .picked
            .iter()
            .any(|key| matches!(key, Key::Channel(..)))
        {
            return;
        }
        let (source, working) = (self.source, self.working);
        let mut channels = Vec::clone(&working.channels);
        let mut mix = Mix::clone(&working.mix);
        // The mastering stage is edited and placed like the others, after all of them.
        channels.extend(working.mix.mastering.as_ref().map(|s| s.channel.clone()));
        let mut placed = BTreeSet::new();
        for &key in self.picked {
            let Key::Channel(id, property) = key else {
                continue;
            };
            let (old, new) = (channel(source, id), channel(working, id));
            let (Some(old), Some(new)) = (old, new) else {
                if let Some(channel) = old.or(new) {
                    copy_channel(&source.mix, &mut mix, channel);
                }
                if old.is_some() {
                    placed.insert(id);
                } else {
                    channels.retain(|channel| channel.id != id);
                }
                continue;
            };
            let row = channels
                .iter_mut()
                .find(|channel| channel.id == id)
                .expect("a channel in both versions stays in the working copy");
            match property {
                P::Presence => unreachable!("the channel is in both versions"),
                P::Name => row.name = old.shared_name(),
                P::Order => {
                    placed.insert(id);
                }
                P::Instrument => {
                    match [new, old].map(Channel::instrument_device) {
                        [Some(DeviceId::Plugin(kept)), Some(DeviceId::Plugin(device))]
                            if kept == device =>
                        {
                            // Only its settings differ. Its curves are rows of their own.
                            copy(&source.mix.units, &mut mix.units, device);
                        }
                        devices => {
                            for device in devices.into_iter().flatten() {
                                copy_device(&source.mix, &mut mix, id, device);
                            }
                            let rows = self.instrument_rows(id, old, new);
                            self.together(RestoreReason::Instrument(id), &rows);
                        }
                    }
                    row.instrument.clone_from(&old.instrument);
                }
                P::Inserts | P::InsertOrder(_) => {
                    for device in one_sided(&new.inserts, &old.inserts) {
                        copy_device(&source.mix, &mut mix, id, device);
                    }
                    row.inserts = Arc::clone(&old.inserts);
                    let rows = self.insert_rows(id, old, new);
                    self.together(RestoreReason::Inserts(id), &rows);
                }
                P::InsertBypass(device) => {
                    copy_flag(&source.mix.bypassed, &mut mix.bypassed, (id, device));
                }
                P::InsertState(device) => {
                    if let DeviceId::Plugin(unit) = device {
                        // The sidechain is a row of its own.
                        let heard = mix.units.get(&unit).and_then(PluginState::sidechain);
                        copy(&source.mix.units, &mut mix.units, unit);
                        if let Some(state) = mix.units.get_mut(&unit) {
                            state.set_sidechain(heard);
                        }
                    }
                }
                P::Sidechain(device) => {
                    if let DeviceId::Plugin(unit) = device
                        && let Some(old) = source.mix.units.get(&unit)
                        && let Some(state) = mix.units.get_mut(&unit)
                    {
                        state.set_sidechain(old.sidechain());
                    }
                }
                P::SendMode(target)
                | P::Value(Param::Send(_, target) | Param::SendPan(_, target)) => {
                    let connected = source.mix.send_mode(id, target).is_some();
                    if connected && working.mix.send_mode(id, target).is_some() {
                        match property {
                            P::Value(param) => copy(&source.mix.values, &mut mix.values, param),
                            _ => copy(&source.mix.send_modes, &mut mix.send_modes, (id, target)),
                        }
                        continue;
                    }
                    self.together(RestoreReason::Send(id, target), &send_rows(id, target));
                    copy_send(&source.mix, &mut mix, id, target);
                    row.sends = row
                        .sends
                        .iter()
                        .filter(|&&(other, _)| other != target)
                        .chain(old.sends.iter().filter(|&&(other, _)| other == target))
                        .copied()
                        .collect();
                }
                P::Value(param) => copy(&source.mix.values, &mut mix.values, param),
                P::Automation(param) => {
                    if let Param::Plugin { device, .. } = param {
                        // A curve cannot arrive before its plug-in or stay without it.
                        let device = DeviceId::Plugin(device);
                        if one_sided(&new.inserts, &old.inserts).any(|other| other == device) {
                            let rows = self.insert_rows(id, old, new);
                            self.together(RestoreReason::Inserts(id), &rows);
                        } else if old.instrument_device() != new.instrument_device()
                            && [old, new]
                                .iter()
                                .any(|channel| channel.instrument_device() == Some(device))
                        {
                            let rows = self.instrument_rows(id, old, new);
                            self.together(RestoreReason::Instrument(id), &rows);
                        }
                    }
                    copy(&source.mix.envelopes, &mut mix.envelopes, param);
                }
                P::Output => row.output = old.output,
                P::Mute => {
                    copy_flag(&source.mix.muted, &mut mix.muted, id);
                    copy_flag(&source.mix.open, &mut mix.open, id);
                }
                P::Solo => copy_flag(&source.mix.solo, &mut mix.solo, id),
                P::SoloSafe => mix.set_solo_safe(id, source.mix.solo_safe(id)),
                P::Active => {
                    if let (Some(stage), Some(old)) = (&mut mix.mastering, &source.mix.mastering) {
                        stage.on = old.on;
                    }
                }
                P::Frozen => copy(&source.mix.frozen, &mut mix.frozen, id),
                P::PlayOverlaps => row.play_overlaps = old.play_overlaps,
                P::TempoMode => row.tempo_mode = old.tempo_mode,
            }
        }
        place_channels(&mut channels, &source.channels, &placed);
        // A stage that only the source has arrived whole with `copy_channel`.
        if let Some(channel) = channels.pop_if(|row| row.id == ChannelId::Mastering)
            && let Some(stage) = &mut mix.mastering
        {
            stage.channel = channel;
        }

        let sources = channels.iter().filter(|row| row.id.is_source()).count();
        if sources > MAX_SOURCE_TRACKS {
            self.refuse(
                RestoreReason::TrackLimit,
                |key| matches!(key, Key::Channel(id, P::Presence) if id.is_source()),
            );
        }
        if channels.iter().filter(|row| row.id.is_group()).count() > MAX_GROUPS {
            self.refuse(
                RestoreReason::GroupLimit,
                |key| matches!(key, Key::Channel(id, P::Presence) if id.is_group()),
            );
        }
        let returns = channels
            .iter()
            .filter(|row| matches!(row.id, ChannelId::Fx(_)));
        if returns.count() > MAX_FX_RETURNS {
            self.refuse(RestoreReason::ReturnLimit, |key| {
                matches!(key, Key::Channel(ChannelId::Fx(_), P::Presence))
            });
        }
        let ids: HashSet<_> = channels.iter().map(Channel::id).collect();
        for channel in &channels {
            for &(target, _) in channel.sends() {
                if !ids.contains(&target) {
                    self.blame(
                        RestoreReason::Return(target),
                        [target, channel.id]
                            .map(|id| Key::Channel(id, P::Presence))
                            .into_iter()
                            .chain(send_rows(channel.id, target)),
                    );
                }
            }
        }
        for channel in &channels {
            let output = channel.output;
            if !ids.contains(&output) && output != ChannelId::Master {
                self.blame(
                    RestoreReason::Group(output),
                    [
                        Key::Channel(output, P::Presence),
                        Key::Channel(channel.id, P::Presence),
                        Key::Channel(channel.id, P::Output),
                    ],
                );
            }
        }
        // Only a connection this restore would break is reported; one already broken stays.
        for channel in &channels {
            for &device in channel.inserts.iter() {
                let DeviceId::Plugin(unit) = device else {
                    continue;
                };
                let heard = |mix: &Mix| mix.units.get(&unit).and_then(PluginState::sidechain);
                let Some(listened) = heard(&mix) else {
                    continue;
                };
                if ids.contains(&listened)
                    || self::channel(source, listened).is_none()
                    || heard(&working.mix) == Some(listened)
                {
                    continue;
                }
                self.blame(
                    RestoreReason::Sidechain(listened),
                    [
                        (listened, P::Presence),
                        (channel.id, P::Presence),
                        (channel.id, P::Sidechain(device)),
                        (channel.id, P::Inserts),
                        (channel.id, P::InsertOrder(device)),
                    ]
                    .map(|(id, property)| Key::Channel(id, property)),
                );
            }
        }
        let (routed, units) = mix.routes(&channels);
        if let Some(cycle) = routing::route_cycle(&routed, &units) {
            let rows = cycle.into_iter().flat_map(|edge| {
                let (output, send, sidechain) = match edge.kind {
                    RouteKind::Output => (Some(Key::Channel(edge.from, P::Output)), None, None),
                    RouteKind::Send => (None, Some(send_rows(edge.from, edge.to)), None),
                    RouteKind::Sidechain(device) => {
                        let rows = [P::Sidechain(device), P::Inserts, P::InsertOrder(device)];
                        (None, None, Some(rows.map(|row| Key::Channel(edge.to, row))))
                    }
                };
                [edge.from, edge.to]
                    .map(|id| Key::Channel(id, P::Presence))
                    .into_iter()
                    .chain(output)
                    .chain(send.into_iter().flatten())
                    .chain(sidechain.into_iter().flatten())
            });
            self.blame(RestoreReason::RoutingCycle, rows);
        }
        drop((routed, units));
        self.song.channels = Arc::new(channels);
        self.song.mix = Arc::new(mix);
    }

    fn takes(&mut self) {
        use TakeProperty as P;

        if !self.picked.iter().any(|key| matches!(key, Key::Take(..))) {
            return;
        }
        let source = self.source;
        let mut takes = Vec::clone(&self.song.takes);
        let mut midi_takes = Vec::clone(&self.song.midi_takes);
        for &key in self.picked {
            let Key::Take(id, property) = key else {
                continue;
            };
            if property == P::Presence {
                copy_row(&source.takes, &mut takes, id, Take::id);
                copy_row(&source.midi_takes, &mut midi_takes, id, MidiTake::id);
                continue;
            }
            self.together(
                RestoreReason::TakeAlignment(id),
                &[P::Position, P::Source, P::Placement].map(|property| Key::Take(id, property)),
            );
            if let (Some(old), Some(take)) = (
                find(&source.takes, id, Take::id),
                find_mut(&mut takes, id, Take::id),
            ) {
                match property {
                    P::Position => {
                        (take.track, take.time) = (old.track, old.time.clone());
                        take.placement = placed(&old.placement, &take.placement);
                        take.warp = old.warp.clone();
                    }
                    P::Source => {
                        self.check_relinked(old.media, take.media, key);
                        take.media = old.media;
                    }
                    P::Placement => take.placement = placed(&take.placement, &old.placement),
                    P::Kind => take.kind = old.kind,
                    P::Gain => take.gain_db = old.gain_db,
                    P::Presence => {}
                }
            } else if let (Some(old), Some(take)) = (
                find(&source.midi_takes, id, MidiTake::id),
                find_mut(&mut midi_takes, id, MidiTake::id),
            ) {
                match property {
                    P::Position => (take.track, take.pulses) = (old.track, old.pulses.clone()),
                    P::Source => take.clips.clone_from(&old.clips),
                    P::Kind => take.kind = old.kind,
                    P::Gain | P::Placement | P::Presence => {}
                }
            }
        }
        self.song.takes = Arc::new(takes);
        self.song.midi_takes = Arc::new(midi_takes);
    }

    fn clips(&mut self) {
        use ClipProperty as P;

        let (source, working) = (self.source, self.working);
        let edits_clips = self
            .picked
            .iter()
            .any(|key| matches!(key, Key::Clip(..) | Key::Note(..) | Key::Cc(..)));
        // A picked row differs, and only the tempo column moves pulses in time.
        let retimed = self.has(Key::Tempo);
        if !edits_clips && !retimed {
            return;
        }
        let events = [source, working].map(event_index);
        let mut touched = BTreeSet::new();
        for &key in self.picked {
            match key {
                Key::Clip(id, _) => {
                    touched.insert(id);
                }
                Key::Note(id, _) | Key::Cc(id, _) => {
                    touched.extend(events.iter().filter_map(|side| Some(side.get(&id)?.0)));
                }
                _ => {}
            }
        }
        if retimed {
            touched.extend(
                working
                    .clips
                    .iter()
                    .filter(|clip| clip.pulse_range().is_some())
                    .map(|clip| clip.id),
            );
        }

        let mut contents = self.events(&touched, &events[0]);
        let mut clips: BTreeMap<_, _> = working
            .clips
            .iter()
            .map(|clip| (clip.id, Arc::clone(clip)))
            .collect();
        let mut mix = Arc::clone(&self.song.mix);
        for &id in &touched {
            let key = |property| Key::Clip(id, property);
            let (old, new) = (clip(source, id), clip(working, id));
            let present = self.has(key(P::Presence));
            if let Some(param) = old.or(new).map(|clip| clip.param())
                && (present || self.has(key(P::Value(param))))
            {
                copy(
                    &source.mix.values,
                    &mut Arc::make_mut(&mut mix).values,
                    param,
                );
            }
            let Some(base) = (if present { old } else { new }) else {
                clips.remove(&id);
                continue;
            };
            let side = |property| old.filter(|_| self.has(key(property))).unwrap_or(base);
            let positioned = side(P::Position);
            let (name, channel) = (side(P::Name).shared_name(), positioned.channel);
            let muted = side(P::Mute).muted;
            let (span, material) = match &side(P::Source).span {
                &ClipSpan::Wav { rate_hz, take, .. } => {
                    let layer = side(P::Layer).layer();
                    let fade = |property, entry: bool| {
                        let (fade_in, fade_out) =
                            side(property).fades().expect("WAV clip has fades");
                        if entry { fade_in } else { fade_out }.ticks()
                    };
                    let media = wav_media(side(P::Source));
                    let ClipSpan::Wav {
                        time,
                        placement,
                        warp,
                        ..
                    } = &positioned.span
                    else {
                        unreachable!("a clip keeps its kind");
                    };
                    let content = side(P::Placement).placement().expect("WAV clip");
                    // The time and warp of a combined placement are derived by `reproject`.
                    let span = ClipSpan::Wav {
                        time: time.clone(),
                        placement: placed(placement, content),
                        warp: warp.clone(),
                        rate_hz,
                        take,
                        fade_in_ticks: fade(P::FadeIn, true),
                        fade_out_ticks: fade(P::FadeOut, false),
                        layer,
                    };
                    if let (Some(old), Some(new)) = (old, new) {
                        let start = |clip: &Clip| clip.source_time_range().map(|time| time.start);
                        if self.has(key(P::Source)) {
                            self.check_relinked(wav_media(old), wav_media(new), key(P::Source));
                        }
                        if start(old) != start(new) || wav_media(old) != wav_media(new) {
                            self.together(
                                RestoreReason::ClipAlignment(id),
                                &[P::Position, P::Source, P::Placement].map(key),
                            );
                        }
                    }
                    (span, Material::Wav(media))
                }
                ClipSpan::Midi { .. } => {
                    let pulses = positioned.pulse_range().expect("MIDI clip has pulses");
                    let length = pulses.end - pulses.start;
                    let Ok(span) = midi::span(&self.song.tempo, pulses.start, length) else {
                        self.blame(RestoreReason::TimeRange, [Key::Tempo, key(P::Position)]);
                        continue;
                    };
                    if present {
                        let rows: Vec<_> = clip_events(base)
                            .flat_map(|event| [event.presence(), event.position()])
                            .collect();
                        self.require(RestoreReason::ClipContents(id), &rows);
                    }
                    let placed = contents.remove(&id).unwrap_or_default();
                    let Material::Midi(current) = &base.material else {
                        unreachable!("MIDI clip")
                    };
                    // Without a valid phrase the merge fails; placement is still worth checking.
                    let phrase = self
                        .phrase(id, length, placed)
                        .filter(|phrase| *phrase != **current)
                        .map_or_else(|| Arc::clone(current), Arc::new);
                    (span, Material::Midi(phrase))
                }
                ClipSpan::Demo(_) => unreachable!("project clip"),
            };
            clips.insert(
                id,
                Arc::new(Clip {
                    id,
                    channel,
                    name,
                    span,
                    material,
                    volume: Vec::new(),
                    muted,
                }),
            );
        }
        for (id, events) in contents {
            self.blame(
                RestoreReason::Clip(id),
                std::iter::once(Key::Clip(id, P::Presence)).chain(
                    events
                        .into_iter()
                        .flat_map(|(_, event)| [event.presence(), event.position()]),
                ),
            );
        }
        self.song.mix = mix;
        self.song.clips = Arc::new(clips.into_values().collect());
    }

    /// The events of every touched clip after the merge, positioned relative to the merged clip.
    fn events(
        &self,
        touched: &BTreeSet<ClipId>,
        source_events: &HashMap<EventId, (ClipId, Event)>,
    ) -> BTreeMap<ClipId, Vec<(i128, Event)>> {
        let shifts: HashMap<_, _> = touched
            .iter()
            .filter_map(|&id| {
                let shift = content_shift(clip(self.source, id)?, clip(self.working, id)?);
                Some((id, shift))
            })
            .collect();
        let start = |host: ClipId, event: Event, from_source: bool| {
            let shift = shifts.get(&host).copied().unwrap_or(0);
            let moved = self.has(Key::Clip(host, ClipProperty::Position));
            i128::from(event.start())
                + match (from_source, moved) {
                    (true, false) => -shift,
                    (false, true) => shift,
                    _ => 0,
                }
        };
        let mut contents = BTreeMap::<_, Vec<_>>::new();
        for (host, event) in touched
            .iter()
            .filter_map(|&id| clip(self.working, id))
            .flat_map(|clip| clip_events(clip).map(|event| (clip.id, event)))
            .filter(|(_, event)| !self.has(event.presence()))
        {
            let old = source_events.get(&event.id());
            let (host, start) = match old {
                Some(&(host, old)) if self.has(event.position()) => (host, start(host, old, true)),
                _ => (host, start(host, event, false)),
            };
            let event = old.map_or(event, |&(_, old)| event.merge(old, |key| self.has(key)));
            contents.entry(host).or_default().push((start, event));
        }
        for &key in self.picked {
            if let Key::Note(id, NoteProperty::Presence) | Key::Cc(id, CcProperty::Presence) = key
                && let Some(&(host, event)) = source_events.get(&id)
            {
                contents
                    .entry(host)
                    .or_default()
                    .push((start(host, event, true), event));
            }
        }
        contents
    }

    fn phrase(
        &mut self,
        clip: ClipId,
        length: u64,
        events: Vec<(i128, Event)>,
    ) -> Option<MidiPhrase> {
        let reason = RestoreReason::ClipEvents(clip);
        let position = Key::Clip(clip, ClipProperty::Position);
        let mut fits = true;
        let mut points = HashMap::new();
        let (mut notes, mut cc) = (Vec::new(), Vec::new());
        for (start, event) in events {
            let end = start + i128::from(event.length());
            let Some(start) = u64::try_from(start)
                .ok()
                .filter(|_| end <= i128::from(length))
            else {
                fits = false;
                self.blame(reason, event.rows().into_iter().chain([position]));
                continue;
            };
            match event {
                Event::Note(note) => notes.push(MidiNote {
                    start_pulse: start,
                    ..note
                }),
                Event::Cc(point) => {
                    let lane = (start, point.channel, point.controller);
                    if let Some(other) = points.insert(lane, event) {
                        fits = false;
                        self.blame(reason, event.rows().into_iter().chain(other.rows()));
                    }
                    cc.push(MidiCc {
                        pulse: start,
                        ..point
                    });
                }
            }
        }
        if !fits {
            return None;
        }
        notes.sort_unstable_by_key(|note| (note.start_pulse, note.id));
        cc.sort_unstable_by_key(|point| (point.pulse, point.id));
        let phrase = MidiPhrase::from_ordered(notes, cc, length).ok();
        if phrase.is_none() {
            self.refuse(reason, |key| {
                matches!(key, Key::Note(..) | Key::Cc(..))
                    || matches!(key, Key::Clip(id, _) if *id == clip)
            });
        }
        phrase
    }

    fn crossfades(&mut self) {
        let mut fades = self.song.crossfades.to_vec();
        for &key in self.picked {
            if let Key::Crossfade(left, right) = key {
                copy_row(&self.source.crossfades, &mut fades, (left, right), |fade| {
                    fade.pair()
                });
            }
        }
        self.song.crossfades = fades.into();
    }

    fn media(&mut self) {
        let known: HashSet<_> = self.song.media.iter().map(MediaSource::id).collect();
        let used: BTreeSet<_> = self
            .song
            .clips
            .iter()
            .filter_map(|clip| match clip.material {
                Material::Wav(media) => Some(media),
                _ => None,
            })
            .chain(self.song.takes.iter().map(Take::media))
            .chain(self.song.mix.frozen_media())
            .filter(|media| !known.contains(media))
            .collect();
        if !used.is_empty() {
            let media = Arc::make_mut(&mut self.song.media);
            media.extend(
                self.source
                    .media
                    .iter()
                    .filter(|media| used.contains(&media.id))
                    .cloned(),
            );
            media.sort_unstable_by_key(MediaSource::id);
        }
        for &key in self.picked {
            let Key::FileTiming(id) = key else {
                continue;
            };
            if let (Some(old), Some(media)) = (
                find(&self.source.media, id, MediaSource::id),
                find_mut(
                    Arc::make_mut(&mut self.song.media).as_mut_slice(),
                    id,
                    MediaSource::id,
                ),
            ) {
                media.file_timing.clone_from(&old.file_timing);
            }
        }
    }

    /// Audio positions follow from the merged placements, tempo, track modes and file tempos.
    fn reproject(&mut self) {
        let tracks: HashSet<_> = self.song.channels.iter().map(Channel::id).collect();
        let song = &self.song;
        let placed = song
            .clips
            .iter()
            .filter(|clip| matches!(clip.material, Material::Wav(_)))
            .map(|clip| clip.channel)
            .chain(song.takes.iter().map(|take| take.track));
        // Audio without its track has no mode; `check_arrangement` reports it.
        if !{ placed }.all(|track| tracks.contains(&track)) {
            return;
        }
        let mut draft = SongSnapshot(Arc::new(self.song.clone())).open();
        match draft.reproject_audio() {
            Ok(()) => {
                let projected = draft.song_snapshot();
                self.song.clips = Arc::clone(&projected.0.clips);
                self.song.takes = Arc::clone(&projected.0.takes);
                self.song.mix = Arc::clone(&projected.0.mix);
                self.song.end_time = projected.0.end_time;
            }
            Err(EditError::TooManyLayers(track)) => self.blame_layers(track),
            Err(EditError::StretchRange(id)) => {
                let rows = self.timing_rows(&[id]);
                self.blame(RestoreReason::StretchRange(id), rows);
            }
            Err(EditError::TimingFade(left, right)) => {
                let rows = self.timing_rows(&[left, right]);
                self.blame(RestoreReason::Fades(left, right), rows);
            }
            Err(_) => {
                let rows: Vec<_> = self
                    .changed
                    .iter()
                    .copied()
                    .filter(|key| {
                        matches!(
                            key,
                            Key::Tempo
                                | Key::FileTiming(_)
                                | Key::Channel(_, ChannelProperty::TempoMode)
                                | Key::Clip(_, ClipProperty::Position | ClipProperty::Placement)
                                | Key::Take(_, TakeProperty::Position | TakeProperty::Placement)
                        )
                    })
                    .collect();
                self.blame(RestoreReason::TimeRange, rows);
            }
        }
    }

    /// The changed rows that decide where the audio of these clips plays.
    fn timing_rows(&self, ids: &[ClipId]) -> Vec<Key> {
        let clips: Vec<_> = [self.source, self.working]
            .into_iter()
            .flat_map(|song| ids.iter().filter_map(|&id| clip(song, id)))
            .collect();
        self.changed
            .iter()
            .copied()
            .filter(|key| match *key {
                Key::Tempo => true,
                Key::Clip(id, _) => ids.contains(&id),
                Key::Crossfade(left, right) => ids.contains(&left) || ids.contains(&right),
                Key::Channel(track, ChannelProperty::TempoMode) => {
                    clips.iter().any(|clip| clip.channel == track)
                }
                Key::FileTiming(media) => clips.iter().any(|clip| wav_media(clip) == media),
                _ => false,
            })
            .collect()
    }

    fn check_arrangement(&mut self) {
        use ClipProperty as C;
        use TakeProperty as T;

        let tempo = self.song.tempo.clone();
        let clips = Arc::clone(&self.song.clips);
        let takes = Arc::clone(&self.song.takes);
        let midi_takes = Arc::clone(&self.song.midi_takes);
        let mix = Arc::clone(&self.song.mix);
        let tracks: HashSet<_> = self.song.channels.iter().map(Channel::id).collect();

        let markers = &self.song.markers;
        if markers.base() == MarkerBase::Musical
            && markers
                .items()
                .last()
                .is_some_and(|marker| tempo.time_at_pulse(marker.at()).is_err())
        {
            self.blame(RestoreReason::TimeRange, [Key::Tempo, Key::Markers]);
        }
        for (&param, envelope) in &mix.envelopes {
            if envelope
                .points()
                .last()
                .is_some_and(|point| tempo.time_at_pulse(point.pulse()).is_err())
                && let Some(id) = automation::automation_channel(&self.song.channels, param)
            {
                self.blame(
                    RestoreReason::TimeRange,
                    [
                        Key::Tempo,
                        Key::Channel(id, ChannelProperty::Automation(param)),
                    ],
                );
            }
        }
        for (id, track) in takes
            .iter()
            .map(|take| (take.id, take.track))
            .chain(midi_takes.iter().map(|take| (take.id, take.track)))
        {
            if !tracks.contains(&track) {
                self.blame(
                    RestoreReason::Track(track),
                    [
                        Key::Channel(track, ChannelProperty::Presence),
                        Key::Take(id, T::Presence),
                        Key::Take(id, T::Position),
                    ],
                );
            }
        }
        for take in midi_takes.iter() {
            let pulses = take.pulse_range();
            if midi::span(&tempo, pulses.start, pulses.end - pulses.start).is_err() {
                self.blame(
                    RestoreReason::TimeRange,
                    [Key::Tempo, Key::Take(take.id, T::Presence)],
                );
            }
        }

        let mut spans = Vec::with_capacity(clips.len());
        for clip in clips.iter() {
            let id = clip.id;
            let rows =
                [C::Presence, C::Position, C::Source].map(|property| Key::Clip(id, property));
            if !tracks.contains(&clip.channel) {
                self.blame(
                    RestoreReason::Track(clip.channel),
                    [
                        Key::Channel(clip.channel, ChannelProperty::Presence),
                        rows[0],
                        rows[1],
                    ],
                );
            }
            // Audio may overlap; its layers are checked once every clip and fade is known to fit.
            if let Some(pulses) = clip.pulse_range() {
                spans.push((clip.channel, pulses.start, pulses.end, id));
                continue;
            }
            let range = clip.source_time_range();
            let fits = range.as_ref().is_some_and(|range| {
                self.media_source(wav_media(clip))
                    .and_then(|media| media.fingerprint().duration().ok())
                    .is_some_and(|duration| range.end <= duration)
            });
            if !fits {
                self.blame(RestoreReason::ClipSource(id), rows);
            }
            if let Some(take_id) = clip.take_id() {
                let covered = find(&takes, take_id, Take::id).is_some_and(|take| {
                    let bounds = take.source_time_range();
                    take.media == wav_media(clip)
                        && range.is_some_and(|range| {
                            bounds.start <= range.start && range.end <= bounds.end
                        })
                });
                if !covered {
                    self.blame(
                        RestoreReason::Take(take_id),
                        [T::Presence, T::Position, T::Source]
                            .map(|property| Key::Take(take_id, property))
                            .into_iter()
                            .chain(rows),
                    );
                }
            }
        }
        spans.sort_unstable();
        let mut last: Option<(ChannelId, u64, ClipId)> = None;
        for (track, start, end, id) in spans {
            let previous = last.filter(|&(other, ..)| other == track);
            if let Some((_, _, other)) = previous.filter(|&(_, until, _)| until > start) {
                self.blame(
                    RestoreReason::ClipOverlap(other, id),
                    [other, id].into_iter().flat_map(|id| {
                        [C::Presence, C::Position].map(|property| Key::Clip(id, property))
                    }),
                );
            }
            if previous.is_none_or(|(_, until, _)| until < end) {
                last = Some((track, end, id));
            }
        }
        self.song.end_time = clips
            .iter()
            .filter_map(|clip| clip.time_range())
            .map(|time| time.end)
            .max()
            .unwrap_or(Time::ZERO);
    }

    /// Only so much overlapping audio can sound at once.
    fn check_layers(&mut self) {
        let clips = self.song.clips.iter().map(Arc::as_ref);
        match check_layers(&self.song.channels, clips, &self.song.crossfades) {
            Ok(()) => {}
            Err(EditError::TooManyLayers(track)) => self.blame_layers(track),
            Err(_) => unreachable!("only the layer limit is checked"),
        }
    }

    fn blame_layers(&mut self, track: ChannelId) {
        let on_track: Vec<_> = [self.source, self.working]
            .into_iter()
            .flat_map(|song| song.clips.iter())
            .filter(|clip| clip.channel == track)
            .collect();
        let rows: Vec<_> = self
            .changed
            .iter()
            .copied()
            .filter(|key| match *key {
                Key::Tempo => true,
                Key::Channel(id, property) => {
                    id == track
                        && matches!(
                            property,
                            ChannelProperty::Presence
                                | ChannelProperty::PlayOverlaps
                                | ChannelProperty::TempoMode
                        )
                }
                Key::Clip(id, _) => on_track.iter().any(|clip| clip.id == id),
                Key::FileTiming(media) => on_track
                    .iter()
                    .any(|clip| clip.material == Material::Wav(media)),
                _ => false,
            })
            .collect();
        self.blame(RestoreReason::TooManyLayers(track), rows);
    }

    /// The original of every frozen track has to fit the merged song too.
    fn check_frozen(&mut self) {
        if self.song.mix.frozen.is_empty() {
            return;
        }
        if self.song.mix.check_frozen_tempo(&self.song.tempo).is_err()
            || Arc::make_mut(&mut self.song.mix)
                .retime_frozen(&self.song.tempo)
                .is_err()
        {
            let rows: Vec<_> = self
                .song
                .mix
                .frozen
                .keys()
                .map(|&id| Key::Channel(id, ChannelProperty::Frozen))
                .collect();
            self.blame(
                RestoreReason::TimeRange,
                rows.into_iter().chain([Key::Tempo]),
            );
            return;
        }
        let song = SongSnapshot(Arc::new(self.song.clone()));
        if let Some(id) = song.open().frozen_fault() {
            let rows = content_rows([self.source, self.working], id, self.changed);
            let open = rows.iter().any(|&key| self.open(key));
            if open || rows.iter().any(|&key| self.has(key)) {
                self.blame(RestoreReason::Frozen(id), rows);
            } else {
                // Something else took what the original needs.
                self.refuse(RestoreReason::Frozen(id), |_| true);
            }
        }
    }

    fn finish(mut self) -> Result<SongSnapshot, VersionError> {
        self.check_frozen();
        let song = SongSnapshot(Arc::new(self.song.clone()));
        // Edge arithmetic assumes that every clip already fits its source and take.
        if self.issues.is_empty() {
            for (left, right) in song.open().fade_faults() {
                let transition = Key::Crossfade(left, right);
                let involved: Vec<_> = if self.open(transition) {
                    vec![transition]
                } else {
                    self.changed
                        .iter()
                        .copied()
                        .filter(|key| match *key {
                            Key::Crossfade(a, b) => {
                                [a, b].iter().any(|id| [left, right].contains(id))
                            }
                            Key::Clip(id, _) => [left, right].contains(&id),
                            _ => false,
                        })
                        .collect()
                };
                self.blame(RestoreReason::Fades(left, right), involved);
            }
        }
        if self.issues.is_empty() {
            self.check_layers();
        }
        if self.issues.is_empty() {
            return Ok(song);
        }
        Err(VersionError::Blocked(
            self.issues
                .into_iter()
                .map(|(reason, rows)| RestoreIssue {
                    reason,
                    changes: rows.open,
                    selected: rows.picked,
                })
                .collect(),
        ))
    }
}

#[derive(Clone, Copy)]
enum Event {
    Note(MidiNote),
    Cc(MidiCc),
}

impl Event {
    fn id(self) -> EventId {
        match self {
            Self::Note(note) => note.id,
            Self::Cc(point) => point.id,
        }
    }

    fn start(self) -> u64 {
        match self {
            Self::Note(note) => note.start_pulse,
            Self::Cc(point) => point.pulse,
        }
    }

    /// A controller point must start before the clip ends.
    fn length(self) -> u64 {
        match self {
            Self::Note(note) => note.duration_pulses,
            Self::Cc(_) => 1,
        }
    }

    fn presence(self) -> Key {
        match self {
            Self::Note(note) => Key::Note(note.id, NoteProperty::Presence),
            Self::Cc(point) => Key::Cc(point.id, CcProperty::Presence),
        }
    }

    fn position(self) -> Key {
        match self {
            Self::Note(note) => Key::Note(note.id, NoteProperty::Position),
            Self::Cc(point) => Key::Cc(point.id, CcProperty::Position),
        }
    }

    /// Rows that decide whether the event fits its clip and controller lane.
    fn rows(self) -> Vec<Key> {
        let mut rows = vec![self.presence(), self.position()];
        match self {
            Self::Note(note) => rows.push(Key::Note(note.id, NoteProperty::Duration)),
            Self::Cc(point) => rows.extend(
                [CcProperty::Channel, CcProperty::Controller]
                    .map(|property| Key::Cc(point.id, property)),
            ),
        }
        rows
    }

    /// Takes the picked properties from `old`, except the position.
    fn merge(self, old: Self, has: impl Fn(Key) -> bool) -> Self {
        match (self, old) {
            (Self::Note(mut note), Self::Note(old)) => {
                let has = |property| has(Key::Note(note.id, property));
                let [duration, channel, pitch, velocity] = [
                    NoteProperty::Duration,
                    NoteProperty::Channel,
                    NoteProperty::Pitch,
                    NoteProperty::Velocity,
                ]
                .map(has);
                if duration {
                    note.duration_pulses = old.duration_pulses;
                }
                if channel {
                    note.channel = old.channel;
                }
                if pitch {
                    note.pitch = old.pitch;
                }
                if velocity {
                    note.velocity = old.velocity;
                }
                Self::Note(note)
            }
            (Self::Cc(mut point), Self::Cc(old)) => {
                let has = |property| has(Key::Cc(point.id, property));
                let [channel, controller, value] = [
                    CcProperty::Channel,
                    CcProperty::Controller,
                    CcProperty::Value,
                ]
                .map(has);
                if channel {
                    point.channel = old.channel;
                }
                if controller {
                    point.controller = old.controller;
                }
                if value {
                    point.value = old.value;
                }
                Self::Cc(point)
            }
            _ => unreachable!("an event ID keeps its type"),
        }
    }
}

fn clip_events(clip: &Clip) -> impl Iterator<Item = Event> + '_ {
    let phrase = match &clip.material {
        Material::Midi(phrase) => Some(phrase),
        _ => None,
    };
    phrase.into_iter().flat_map(|phrase| {
        phrase
            .notes()
            .iter()
            .copied()
            .map(Event::Note)
            .chain(phrase.cc().iter().copied().map(Event::Cc))
    })
}

fn event_index(song: &Song) -> HashMap<EventId, (ClipId, Event)> {
    song.clips
        .iter()
        .flat_map(|clip| clip_events(clip).map(|event| (event.id(), (clip.id, event))))
        .collect()
}

/// How far the same material moved relative to the clip start. Trimming the left edge
/// renumbers every event in the clip, while moving the clip leaves them alone.
fn content_shift(old: &Clip, new: &Clip) -> i128 {
    let (Some(before), Some(after)) = (old.pulse_range(), new.pulse_range()) else {
        return 0;
    };
    if before.start == after.start || before.end - before.start == after.end - after.start {
        return 0;
    }
    let starts: HashMap<_, _> = clip_events(old)
        .map(|event| (event.id(), event.start()))
        .collect();
    let mut shifts = BTreeMap::<i128, usize>::new();
    for event in clip_events(new) {
        if let Some(&start) = starts.get(&event.id()) {
            *shifts
                .entry(i128::from(start) - i128::from(event.start()))
                .or_default() += 1;
        }
    }
    match shifts.into_iter().max_by_key(|&(_, count)| count) {
        Some((shift, _)) => shift,
        None if before.end == after.end => i128::from(after.start) - i128::from(before.start),
        None => 0,
    }
}

/// The tracks whose frozen originals differ, or exist in one version only.
pub(super) fn refrozen(songs: [&Song; 2]) -> Vec<ChannelId> {
    let [a, b] = songs.map(|song| &song.mix.frozen);
    let owners: BTreeSet<_> = a.keys().chain(b.keys()).copied().collect();
    owners
        .into_iter()
        .filter(|id| match (a.get(id), b.get(id)) {
            (Some(a), Some(b)) => !b.same_original(a, &songs[1].tempo),
            _ => true,
        })
        .collect()
}

/// The changed rows about what a track plays and what processes it, on either side.
pub(super) fn content_rows(songs: [&Song; 2], id: ChannelId, changed: &HashSet<Key>) -> Vec<Key> {
    use ChannelProperty as P;

    let on_track = |clip: &Arc<Clip>| clip.channel == id;
    let clips: HashSet<_> = songs
        .iter()
        .flat_map(|song| song.clips.iter().filter(|clip| on_track(clip)))
        .map(|clip| clip.id)
        .collect();
    let events: HashSet<_> = songs
        .iter()
        .flat_map(|song| song.clips.iter().filter(|clip| on_track(clip)))
        .flat_map(|clip| midi::event_ids(clip))
        .collect();
    let takes: HashSet<_> = songs
        .iter()
        .flat_map(|song| {
            let audio = song.takes.iter().map(|take| (take.id, take.track));
            audio.chain(song.midi_takes.iter().map(|take| (take.id, take.track)))
        })
        .filter(|&(_, track)| track == id)
        .map(|(take, _)| take)
        .collect();
    // A track that only one version has comes or goes with everything on it.
    let alone = songs.map(|song| channel(song, id).is_some()) != [true; 2];
    let mut rows: Vec<_> = changed
        .iter()
        .copied()
        .filter(|key| match *key {
            Key::Channel(channel, property) => {
                channel == id
                    && match property {
                        P::Frozen
                        | P::Instrument
                        | P::Inserts
                        | P::InsertOrder(_)
                        | P::InsertBypass(_)
                        | P::InsertState(_)
                        | P::Sidechain(_)
                        | P::PlayOverlaps
                        | P::TempoMode
                        | P::Automation(Param::Plugin { .. }) => true,
                        P::Presence => alone,
                        _ => false,
                    }
            }
            Key::Clip(clip, _) => clips.contains(&clip),
            Key::Crossfade(left, right) => clips.contains(&left) || clips.contains(&right),
            Key::Take(take, _) => takes.contains(&take),
            Key::Note(event, _) | Key::Cc(event, _) => events.contains(&event),
            Key::Tempo | Key::Meter | Key::Markers | Key::StretchNewTracks | Key::FileTiming(_) => {
                false
            }
        })
        .collect();
    rows.sort_unstable();
    rows
}

/// The order of channel kinds in a project: tracks, groups, FX returns, then the master.
const fn rank(id: ChannelId) -> u8 {
    match id {
        ChannelId::Group(_) => 1,
        ChannelId::Fx(_) | ChannelId::Reverb | ChannelId::Delay => 2,
        ChannelId::Master => 3,
        ChannelId::Mastering => 4,
        _ => 0,
    }
}

/// Puts each placed channel after its nearest preceding neighbor from the source order.
fn place_channels(channels: &mut Vec<Channel>, source: &[Channel], placed: &BTreeSet<ChannelId>) {
    let mut moved = HashMap::new();
    channels.retain(|channel| {
        let stays = !placed.contains(&channel.id);
        if !stays {
            moved.insert(channel.id, channel.clone());
        }
        stays
    });
    for (ix, old) in source.iter().enumerate() {
        if !placed.contains(&old.id) {
            continue;
        }
        let kind = rank(old.id);
        let at = source[..ix]
            .iter()
            .rev()
            .filter(|before| rank(before.id) == kind)
            .find_map(|before| channels.iter().position(|channel| channel.id == before.id))
            .map_or_else(
                || channels.iter().filter(|row| rank(row.id) < kind).count(),
                |ix| ix + 1,
            );
        let channel = moved.remove(&old.id).unwrap_or_else(|| old.clone());
        channels.insert(at, channel);
    }
}

/// `content` starting where `position` is anchored.
fn placed(position: &AudioPlacement, content: &AudioPlacement) -> AudioPlacement {
    AudioPlacement::new(
        content.source(),
        position.anchor().clone(),
        content.take_timing().cloned(),
        content.speed_ppm(),
    )
    .expect("the parts of valid placements are valid")
}

fn wav_media(clip: &Clip) -> MediaId {
    match clip.material {
        Material::Wav(media) => media,
        _ => unreachable!("WAV clip"),
    }
}

fn send_rows(source: ChannelId, target: ChannelId) -> [Key; 3] {
    [
        ChannelProperty::Value(Param::Send(source, target)),
        ChannelProperty::Value(Param::SendPan(source, target)),
        ChannelProperty::SendMode(target),
    ]
    .map(|property| Key::Channel(source, property))
}

fn channel(song: &Song, id: ChannelId) -> Option<&Channel> {
    let mastering = song.mix.mastering.as_ref().map(|stage| &stage.channel);
    song.channels
        .iter()
        .chain(mastering)
        .find(|channel| channel.id == id)
}

fn clip(song: &Song, id: ClipId) -> Option<&Arc<Clip>> {
    find(&song.clips, id, |clip| clip.id)
}

fn find<T, K: Ord>(rows: &[T], id: K, key: impl Fn(&T) -> K) -> Option<&T> {
    rows.binary_search_by_key(&id, key).ok().map(|ix| &rows[ix])
}

fn find_mut<T, K: Ord>(rows: &mut [T], id: K, key: impl Fn(&T) -> K) -> Option<&mut T> {
    rows.binary_search_by_key(&id, key)
        .ok()
        .map(|ix| &mut rows[ix])
}

/// Makes `to` agree with `from` about one row: replaced, inserted or removed.
fn copy_row<T: Clone, K: Ord + Copy>(
    from: &[T],
    to: &mut Vec<T>,
    id: K,
    key: impl Fn(&T) -> K + Copy,
) {
    match (find(from, id, key), to.binary_search_by_key(&id, key)) {
        (Some(row), Ok(ix)) => to[ix] = row.clone(),
        (Some(row), Err(ix)) => to.insert(ix, row.clone()),
        (None, Ok(ix)) => {
            to.remove(ix);
        }
        (None, Err(_)) => {}
    }
}

fn copy<K: Ord, V: Clone>(from: &BTreeMap<K, V>, to: &mut BTreeMap<K, V>, key: K) {
    match from.get(&key) {
        Some(value) => {
            to.insert(key, value.clone());
        }
        None => {
            to.remove(&key);
        }
    }
}

fn copy_flag<K: Ord>(from: &BTreeSet<K>, to: &mut BTreeSet<K>, key: K) {
    if from.contains(&key) {
        to.insert(key);
    } else {
        to.remove(&key);
    }
}

/// Devices that only one of two insert chains has.
pub(super) fn one_sided<'a>(
    a: &'a [DeviceId],
    b: &'a [DeviceId],
) -> impl Iterator<Item = DeviceId> + 'a {
    let only = |chain: &'a [DeviceId], other: &'a [DeviceId]| {
        chain
            .iter()
            .copied()
            .filter(move |device| !other.contains(device))
    };
    only(a, b).chain(only(b, a))
}

/// Copies or removes everything the mix holds for a device that only one version has.
fn copy_device(from: &Mix, to: &mut Mix, channel: ChannelId, device: DeviceId) {
    if let DeviceId::Plugin(unit) = device {
        copy(&from.units, &mut to.units, unit);
        to.take_device_curves(unit);
        for (address, envelope) in from.device_curves(unit) {
            let param = Param::Plugin {
                device: unit,
                address,
            };
            to.envelopes.insert(param, envelope.clone());
        }
    }
    copy_flag(&from.bypassed, &mut to.bypassed, (channel, device));
}

fn copy_send(from: &Mix, to: &mut Mix, source: ChannelId, target: ChannelId) {
    for param in [Param::Send(source, target), Param::SendPan(source, target)] {
        copy(&from.values, &mut to.values, param);
    }
    copy(&from.send_modes, &mut to.send_modes, (source, target));
}

/// Copies or removes everything the mix holds for a channel that only one version has.
fn copy_channel(from: &Mix, to: &mut Mix, channel: &Channel) {
    let id = channel.id;
    if id == ChannelId::Mastering {
        to.mastering.clone_from(&from.mastering);
        copy(&from.values, &mut to.values, Param::MasteringTarget);
    }
    for param in [Param::Gain(id), Param::Pan(id)] {
        copy(&from.values, &mut to.values, param);
        copy(&from.envelopes, &mut to.envelopes, param);
    }
    copy_flag(&from.muted, &mut to.muted, id);
    copy_flag(&from.open, &mut to.open, id);
    copy_flag(&from.solo, &mut to.solo, id);
    copy_flag(&from.safe_switched, &mut to.safe_switched, id);
    copy(&from.frozen, &mut to.frozen, id);
    for device in channel
        .inserts
        .iter()
        .copied()
        .chain(channel.instrument_device())
    {
        copy_device(from, to, id, device);
    }
    for &(target, _) in channel.sends() {
        copy_send(from, to, id, target);
    }
}

#[cfg(test)]
pub(super) mod tests;
