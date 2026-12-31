use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use thiserror::Error;
use uuid::Uuid;

use crate::{
    demo,
    history::{DecisionEdit, Edit, History, Switch},
    review::{self, Block, Decision, Proposal, Status},
    time::{MIDI_PPQ, TICKS_PER_SECOND, TempoMap, TempoRate, Time},
};

pub mod automation;
pub mod editing;
pub mod effects;
mod fades;
#[cfg(test)]
mod fixtures;
mod import;
mod layers;
use layers::check_layers;
pub mod live;
pub mod media;
pub mod midi;
pub mod print;
pub(crate) mod proposal;
pub mod references;
pub mod routing;
pub mod storage;
mod takes;
pub mod timing;
pub mod versions;
use timing::{AudioPlacement, AudioTempo, AudioWarp, FileTiming};

use editing::ClipEdit;
use effects::{BuiltInEffect, EffectParameter};
pub use fades::Crossfade;
use media::MediaRelink;
use midi::{MidiEdit, MidiPhrase, PIANO_NAME};
use routing::{ParameterValues, PluginState, RoutingEdit, SEND_SILENCE_DB, SendMode};
pub use takes::{CompSelection, RecordDelta, RecordedPass, RecordedTrack, Take, TakeId, TakeKind};

pub const SONG: &str = "밤의 편지";
pub const BRANCH: &str = "main";
pub const DEFAULT_TARGET_LUFS: f32 = -14.;
pub const BARS: usize = 64;
pub const RANGE: Range<f64> = 16.0..32.0;
pub const MAX_SOURCE_TRACKS: usize = 128;
pub const MAX_WAV_VOICES_PER_TRACK: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChannelId {
    Vocal,
    Piano,
    Strings,
    Bass,
    Drums,
    Guitar,
    Pad,
    Harmony,
    Reverb,
    Delay,
    Master,
    /// The stage after Master. Not one of [`Session::channels`].
    Mastering,
    Track(u64),
    Fx(Uuid),
    /// A bus that other channels play into.
    Group(Uuid),
}
impl ChannelId {
    pub const fn is_source(self) -> bool {
        !matches!(
            self,
            Self::Reverb
                | Self::Delay
                | Self::Master
                | Self::Mastering
                | Self::Fx(_)
                | Self::Group(_)
        )
    }

    pub const fn is_group(self) -> bool {
        matches!(self, Self::Group(_))
    }

    pub const fn can_send(self) -> bool {
        self.is_source() || self.is_group()
    }

    /// Returns are solo safe until that is switched off, everything else once it is switched on.
    const fn starts_solo_safe(self) -> bool {
        !self.can_solo() && !matches!(self, Self::Master | Self::Mastering)
    }

    pub const fn can_solo(self) -> bool {
        self.is_source() || self.is_group()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ClipId {
    Take3,
    Take4,
    Piano,
    Strings,
    Bass,
    Drums,
    Guitar,
    Pad,
    Harmony,
    Project(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub struct MediaId(u64);

impl MediaId {
    pub const fn get(self) -> u64 {
        self.0
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DeviceId {
    Eq,
    Comp,
    Glue,
    Plate,
    Tape,
    Limiter,
    Plugin(Uuid),
}
impl DeviceId {
    fn demo_name(self) -> Option<&'static str> {
        Some(match self {
            Self::Eq => "EQ",
            Self::Comp => "Compressor",
            Self::Glue => "Glue",
            Self::Plate => "Plate",
            Self::Tape => "Tape",
            Self::Limiter => "Limiter",
            Self::Plugin(_) => return None,
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChangeId {
    VocalEq,
    PianoEq,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Instrument {
    BuiltIn(&'static str),
    Plugin { id: Uuid, name: Arc<str> },
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Channel {
    pub(crate) id: ChannelId,
    pub(crate) name: Arc<str>,
    pub(crate) inserts: Arc<[DeviceId]>,
    pub(crate) gain_db: f32,
    pub(crate) pan: f32,
    pub(crate) sends: Arc<[(ChannelId, f32)]>,
    /// Master or a group. Master's own value is unused.
    pub(crate) output: ChannelId,
    pub(crate) peak_dbfs: Option<f32>,
    pub(crate) instrument: Option<Instrument>,
    pub(crate) play_overlaps: bool,
    pub(crate) tempo_mode: AudioTempo,
    pub(crate) overview: Vec<(f64, f64)>,
}
impl Channel {
    fn plain(id: ChannelId, name: Arc<str>) -> Self {
        Self {
            id,
            name,
            inserts: Arc::default(),
            gain_db: 0.,
            pan: 0.,
            sends: Arc::default(),
            output: ChannelId::Master,
            peak_dbfs: None,
            instrument: None,
            play_overlaps: false,
            tempo_mode: AudioTempo::Fixed,
            overview: Vec::new(),
        }
    }

    pub const fn id(&self) -> ChannelId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn shared_name(&self) -> Arc<str> {
        Arc::clone(&self.name)
    }

    pub fn inserts(&self) -> &[DeviceId] {
        &self.inserts
    }

    pub fn sends(&self) -> &[(ChannelId, f32)] {
        &self.sends
    }

    pub const fn output(&self) -> ChannelId {
        self.output
    }

    pub const fn peak_dbfs(&self) -> Option<f32> {
        self.peak_dbfs
    }

    pub const fn tempo_mode(&self) -> AudioTempo {
        self.tempo_mode
    }

    pub const fn play_overlaps(&self) -> bool {
        self.play_overlaps
    }

    pub fn instrument(&self) -> Option<&str> {
        Some(match self.instrument.as_ref()? {
            Instrument::BuiltIn(name) => name,
            Instrument::Plugin { name, .. } => name,
        })
    }

    pub fn instrument_device(&self) -> Option<DeviceId> {
        match self.instrument {
            Some(Instrument::Plugin { id, .. }) => Some(DeviceId::Plugin(id)),
            _ => None,
        }
    }

    /// The plug-in instrument, if there is one, then the inserts in order.
    pub fn plugins(&self) -> impl Iterator<Item = Uuid> {
        self.instrument_device()
            .into_iter()
            .chain(self.inserts.iter().copied())
            .filter_map(|device| match device {
                DeviceId::Plugin(id) => Some(id),
                _ => None,
            })
    }

    pub fn is_instrument(&self) -> bool {
        matches!(self.id, ChannelId::Track(_)) && self.instrument.is_some()
    }

    pub fn is_audio_track(&self) -> bool {
        matches!(self.id, ChannelId::Track(_)) && !self.is_instrument()
    }

    pub fn overview(&self) -> &[(f64, f64)] {
        &self.overview
    }

    pub fn levels(&self) -> [Option<f32>; 2] {
        [self.peak_dbfs, self.peak_dbfs.map(|db| db - 2.)]
    }
    pub fn input(&self) -> &str {
        self.instrument().unwrap_or(match self.id {
            ChannelId::Master => "Mix bus",
            ChannelId::Mastering => "Master",
            ChannelId::Delay | ChannelId::Reverb | ChannelId::Fx(_) => "FX return",
            ChannelId::Vocal => "In 1",
            ChannelId::Harmony => "In 2",
            ChannelId::Guitar => "In 3",
            ChannelId::Track(_) => "WAV",
            ChannelId::Group(_) => "Group bus",
            _ => "MIDI",
        })
    }
}
/// The edit for pressing a button, or `None` if that changes nothing.
fn pressed(switch: Switch, on: bool, changes: Vec<(Switch, bool)>) -> Option<Edit> {
    match changes[..] {
        [] => None,
        [(changed, on)] if changed == switch => Some(Edit::Toggle {
            switch,
            before: !on,
        }),
        _ => Some(Edit::Press {
            switch,
            on,
            changes: changes.into(),
        }),
    }
}

/// The groups a channel plays through, nearest first. Routing has no cycles, so the walk ends.
pub(crate) fn output_groups(
    channels: &[Channel],
    id: ChannelId,
) -> impl Iterator<Item = ChannelId> + '_ {
    let next = move |id| {
        channels
            .iter()
            .find(|channel| channel.id == id)
            .map(Channel::output)
            .filter(|output| output.is_group())
    };
    std::iter::successors(next(id), move |&group| next(group))
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Clip {
    pub(crate) id: ClipId,
    pub(crate) channel: ChannelId,
    pub(crate) name: Arc<str>,
    pub(crate) span: ClipSpan,
    pub(crate) material: Material,
    pub(crate) volume: Vec<(f64, f32)>,
    /// Only MIDI clips can be muted.
    pub(crate) muted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ClipSpan {
    Demo(Range<f64>),
    Wav {
        time: Range<Time>,
        placement: AudioPlacement,
        warp: AudioWarp,
        layer: u64,
        rate_hz: u32,
        take: Option<TakeId>,
        fade_in_ticks: u64,
        fade_out_ticks: u64,
    },
    Midi {
        start_pulse: u64,
        length_pulses: u64,
        time: Range<Time>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Material {
    Audio(Vec<(f32, f32)>),
    DemoMidi(Vec<Note>),
    Midi(Arc<MidiPhrase>),
    Wav(MediaId),
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Note {
    pub pitch: u8,
    pub start: f64,
    pub duration: f64,
    pub velocity: u8,
}
impl Clip {
    pub const fn layer(&self) -> u64 {
        match self.span {
            ClipSpan::Wav { layer, .. } => layer,
            ClipSpan::Demo(_) | ClipSpan::Midi { .. } => 0,
        }
    }

    pub const fn id(&self) -> ClipId {
        self.id
    }

    pub const fn channel(&self) -> ChannelId {
        self.channel
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn shared_name(&self) -> Arc<str> {
        Arc::clone(&self.name)
    }

    pub const fn material(&self) -> &Material {
        &self.material
    }

    pub const fn is_midi(&self) -> bool {
        matches!(self.span, ClipSpan::Midi { .. })
    }

    /// Whether an instrument leaves this part out.
    pub const fn muted(&self) -> bool {
        self.muted
    }

    pub fn volume(&self) -> &[(f64, f32)] {
        &self.volume
    }

    pub fn beat_range(&self, tempo: &TempoMap) -> Range<f64> {
        match &self.span {
            ClipSpan::Demo(beats) => beats.clone(),
            ClipSpan::Wav { time, .. } => tempo.beat_at(time.start)..tempo.beat_at(time.end),
            ClipSpan::Midi {
                start_pulse,
                length_pulses,
                ..
            } => {
                *start_pulse as f64 / MIDI_PPQ as f64
                    ..(start_pulse + length_pulses) as f64 / MIDI_PPQ as f64
            }
        }
    }

    pub fn pulse_range(&self) -> Option<Range<u64>> {
        match self.span {
            ClipSpan::Midi {
                start_pulse,
                length_pulses,
                ..
            } => Some(start_pulse..start_pulse + length_pulses),
            _ => None,
        }
    }

    pub const fn take_id(&self) -> Option<TakeId> {
        match self.span {
            ClipSpan::Demo(_) | ClipSpan::Midi { .. } => None,
            ClipSpan::Wav { take, .. } => take,
        }
    }

    /// The absolute, half-open span of a project clip.
    pub fn time_range(&self) -> Option<Range<Time>> {
        match &self.span {
            ClipSpan::Demo(_) => None,
            ClipSpan::Wav { time, .. } | ClipSpan::Midi { time, .. } => Some(time.clone()),
        }
    }

    /// The lengths of the standalone in/out fades on a WAV clip.
    pub fn fades(&self) -> Option<(Time, Time)> {
        match self.span {
            ClipSpan::Wav {
                fade_in_ticks,
                fade_out_ticks,
                ..
            } => Some((
                Time::from_ticks(fade_in_ticks),
                Time::from_ticks(fade_out_ticks),
            )),
            _ => None,
        }
    }

    pub fn placement(&self) -> Option<&AudioPlacement> {
        match &self.span {
            ClipSpan::Wav { placement, .. } => Some(placement),
            _ => None,
        }
    }
    pub fn audio_warp(&self) -> Option<&AudioWarp> {
        match &self.span {
            ClipSpan::Wav { warp, .. } => Some(warp),
            _ => None,
        }
    }

    /// The exact half-open source span, in source-relative ticks.
    pub fn source_time_range(&self) -> Option<Range<Time>> {
        self.placement().map(AudioPlacement::source)
    }

    /// The half-open range of native frames intersecting the exact source span.
    pub fn source_frames(&self) -> Option<Range<u64>> {
        let (source, frame_ticks) = self.source_frame_scale()?;
        Some(source.start.ticks() / frame_ticks..source.end.ticks().div_ceil(frame_ticks))
    }

    /// Exact source boundaries expressed in native frames, without frame rounding.
    pub fn source_frame_bounds(&self) -> Option<Range<f64>> {
        let (source, frame_ticks) = self.source_frame_scale()?;
        let frame_ticks = frame_ticks as f64;
        Some(source.start.ticks() as f64 / frame_ticks..source.end.ticks() as f64 / frame_ticks)
    }

    fn source_frame_scale(&self) -> Option<(Range<Time>, u64)> {
        let ClipSpan::Wav { rate_hz, .. } = self.span else {
            return None;
        };
        let frame_ticks = Time::from_frames(1, rate_hz).ok()?.ticks();
        Some((self.source_time_range()?, frame_ticks))
    }

    pub fn is_audio(&self) -> bool {
        matches!(self.material, Material::Audio(_) | Material::Wav(_))
    }
    pub fn param(&self) -> Param {
        if self.is_audio() {
            Param::ClipGain(self.id)
        } else {
            Param::Velocity(self.id)
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Param {
    Gain(ChannelId),
    Send(ChannelId, ChannelId),
    SendPan(ChannelId, ChannelId),
    Pan(ChannelId),
    ClipGain(ClipId),
    Velocity(ClipId),
    /// A plug-in's own parameter, from 0 to 1. Only a curve can hold one: its base value is part of
    /// the plug-in's settings.
    Plugin {
        device: Uuid,
        address: u64,
    },
    /// The base value of a built-in effect's parameter, in its own unit. Its curve is under
    /// [`Param::curve`].
    Effect {
        device: Uuid,
        parameter: EffectParameter,
    },
    MasteringTarget,
}
impl Param {
    pub fn accepts(self, value: f32) -> bool {
        let (min, max) = self.bounds();
        (min..=max).contains(&value) && (!self.integral() || value.fract() == 0.)
    }
    pub fn bounds(self) -> (f32, f32) {
        match self {
            Self::Gain(_) | Self::ClipGain(_) => (-48., 6.),
            Self::Send(_, ChannelId::Fx(_)) => (SEND_SILENCE_DB, 10.),
            Self::Send(..) => (-48., 0.),
            Self::Pan(_) | Self::SendPan(..) => (-100., 100.),
            Self::Velocity(_) => (1., 200.),
            Self::MasteringTarget => (-30., -6.),
            Self::Plugin { .. } => (0., 1.),
            Self::Effect { parameter, .. } => {
                let spec = parameter.spec();
                (spec.minimum, spec.maximum)
            }
        }
    }
    pub fn integral(self) -> bool {
        match self {
            Self::Pan(_) | Self::SendPan(..) | Self::Velocity(_) => true,
            Self::Effect { parameter, .. } => {
                matches!(parameter.spec().scale, effects::Scale::Stepped)
            }
            _ => false,
        }
    }
    /// The parameter a curve is stored under.
    pub fn curve(self) -> Param {
        match self {
            Self::Effect { device, parameter } => Self::Plugin {
                device,
                address: parameter.address(),
            },
            param => param,
        }
    }
    pub fn is_silent_send(self, db: f32) -> bool {
        matches!(self, Self::Send(_, ChannelId::Fx(_))) && db == SEND_SILENCE_DB
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Automation {
    pub channel: ChannelId,
    pub hz: u16,
    pub start: f64,
    pub end: f64,
    pub db: f32,
}
/// A change to a built-in effect's settings.
#[derive(Debug, Clone)]
pub struct EffectDelta {
    pub device: DeviceId,
    pub channel: ChannelId,
    pub effect: BuiltInEffect,
    pub before: ParameterValues,
    pub after: ParameterValues,
}

impl EffectDelta {
    /// Each changed parameter with its values before and after.
    pub fn changes(&self) -> impl Iterator<Item = (EffectParameter, f32, f32)> {
        self.before
            .iter()
            .zip(self.after.iter())
            .filter(|(before, after)| before.1 != after.1)
            .map(|(&(address, before), &(_, after))| {
                let parameter = self
                    .effect
                    .parameter(address)
                    .expect("built-in parameter address");
                (parameter, before as f32, after as f32)
            })
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Mastering {
    on: bool,
    channel: Channel,
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Mix {
    mastering: Option<Mastering>,
    envelopes: BTreeMap<Param, automation::Envelope>,
    values: BTreeMap<Param, f32>,
    muted: BTreeSet<ChannelId>,
    solo: BTreeSet<ChannelId>,
    /// Where solo safe is not what [`ChannelId::starts_solo_safe`] says.
    safe_switched: BTreeSet<ChannelId>,
    /// Opened by hand although a group they play through is muted.
    open: BTreeSet<ChannelId>,
    bypassed: BTreeSet<(ChannelId, DeviceId)>,
    eq: BTreeMap<ChangeId, Automation>,
    units: BTreeMap<Uuid, PluginState>,
    send_modes: BTreeMap<(ChannelId, ChannelId), SendMode>,
    /// The original of each track that plays printed audio instead. Nothing here plays.
    frozen: BTreeMap<ChannelId, Arc<print::FrozenSource>>,
}

impl Mix {
    fn solo_safe(&self, id: ChannelId) -> bool {
        self.safe_switched.contains(&id) != id.starts_solo_safe()
    }

    fn set_solo_safe(&mut self, id: ChannelId, safe: bool) {
        if safe == id.starts_solo_safe() {
            self.safe_switched.remove(&id);
        } else {
            self.safe_switched.insert(id);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavePoint {
    instance: u64,
    generation: u64,
    next_checkpoint: u64,
    serials: Vec<(versions::BranchId, u64)>,
}

#[non_exhaustive]
pub struct Session {
    origin: u64,
    revision: u64,
    structure_revision: u64,
    pub(crate) proposals: Option<[Proposal; 2]>,
    pub(crate) preview: bool,
    history: History,
    versions: versions::VersionBook,
    media_home: Option<PathBuf>,
    channels: Arc<Vec<Channel>>,
    clips: Arc<Vec<Arc<Clip>>>,
    media: Arc<Vec<MediaSource>>,
    takes: Arc<Vec<Take>>,
    midi_takes: Arc<Vec<midi::MidiTake>>,
    crossfades: Arc<[Crossfade]>,
    approvals: Arc<Vec<Arc<proposal::ApprovalRecord>>>,
    /// Newest checkpoint of each other branch that this music already includes.
    merged: Arc<[versions::CheckpointId]>,
    proposal_permission_generation: u64,
    tempo: TempoMap,
    markers: timing::MarkerTrack,
    tempo_view: Option<(u16, u16)>,
    stretch_new_tracks: bool,
    end_time: Time,
    saved: Arc<Mix>,
    mix: Arc<Mix>,
    next_channel: u64,
    next_clip: u64,
    next_media: u64,
    next_take: u64,
    next_event: u64,
}
impl Session {
    pub fn demo() -> Self {
        Self::new(true)
    }

    pub fn empty() -> Self {
        Self::new(false)
    }

    fn next_origin() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    fn new(is_demo: bool) -> Self {
        let origin = Self::next_origin();
        let (channels, clips, tempo, end_time) = if is_demo {
            let tempo = TempoMap::demo();
            let end = tempo
                .time_at_pulse(tempo.bar_start(BARS as u64 + 1).expect("demo bar"))
                .expect("demo duration");
            (demo::channels(), demo::clips(), tempo, end)
        } else {
            (
                vec![Channel::plain(ChannelId::Master, Arc::from("Master"))],
                Vec::new(),
                TempoMap::audio(),
                Time::ZERO,
            )
        };
        let mut saved = Mix::default();
        for c in &channels {
            saved.values.insert(Param::Gain(c.id), c.gain_db);
            saved.values.insert(Param::Pan(c.id), c.pan);
            for &(target, db) in c.sends() {
                saved.values.insert(Param::Send(c.id, target), db);
            }
        }
        for clip in &clips {
            saved
                .values
                .insert(clip.param(), if clip.is_audio() { 0. } else { 100. });
        }
        let saved = Arc::new(saved);
        Self {
            channels: Arc::new(channels),
            clips: Arc::new(clips.into_iter().map(Arc::new).collect()),
            media: Arc::default(),
            takes: Arc::default(),
            midi_takes: Arc::default(),
            crossfades: Arc::default(),
            approvals: Arc::default(),
            merged: Arc::default(),
            proposal_permission_generation: 0,
            tempo,
            markers: timing::MarkerTrack::default(),
            tempo_view: None,
            stretch_new_tracks: false,
            end_time,
            mix: Arc::clone(&saved),
            origin,
            revision: 0,
            structure_revision: 0,
            proposals: is_demo.then(|| review::proposals(origin)),
            preview: is_demo,
            history: History::default(),
            versions: versions::VersionBook::new(origin),
            media_home: None,
            saved,
            next_channel: 0,
            next_clip: 0,
            next_media: 0,
            next_take: 1,
            next_event: 1,
        }
    }

    pub fn is_demo(&self) -> bool {
        self.proposals.is_some()
    }

    pub const fn tempo(&self) -> &TempoMap {
        &self.tempo
    }

    pub fn stretch_new_tracks(&self) -> bool {
        self.stretch_new_tracks
    }

    fn new_audio_tempo(&self) -> AudioTempo {
        if self.stretch_new_tracks {
            AudioTempo::Stretch
        } else {
            AudioTempo::Follow
        }
    }

    pub fn approval_generation(&self) -> u64 {
        self.proposal_permission_generation
    }

    pub fn markers(&self) -> &timing::MarkerTrack {
        &self.markers
    }

    pub fn tempo_view(&self) -> (u16, u16) {
        self.tempo_view.unwrap_or((60, 240))
    }

    pub fn set_tempo_view(&mut self, min: u16, max: u16) -> Result<(), EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        if min == 0 || min >= max {
            return Err(EditError::InvalidTiming(
                crate::time::TimeError::InvalidTempo,
            ));
        }
        if self.tempo_view() != (min, max) {
            self.versions.touch().map_err(|_| EditError::Exhausted)?;
            self.tempo_view = ((min, max) != (60, 240)).then_some((min, max));
        }
        Ok(())
    }

    pub const fn end_time(&self) -> Time {
        self.end_time
    }

    pub fn channels(&self) -> &[Channel] {
        &self.channels
    }

    /// The mastering stage, once it has been turned on for the first time.
    pub fn mastering(&self) -> Option<&Channel> {
        self.mix.mastering.as_ref().map(|stage| &stage.channel)
    }

    pub fn mastering_on(&self) -> bool {
        self.mix.mastering.as_ref().is_some_and(|stage| stage.on)
    }

    pub fn channel(&self, id: ChannelId) -> Option<&Channel> {
        if id == ChannelId::Mastering {
            return self.mastering();
        }
        self.channels.iter().find(|c| c.id == id)
    }

    pub fn clips(&self) -> &[Arc<Clip>] {
        &self.clips
    }

    pub fn crossfades(&self) -> &[Crossfade] {
        &self.crossfades
    }

    pub fn clip(&self, id: ClipId) -> Option<&Arc<Clip>> {
        if self.is_demo() {
            return self.clips.iter().find(|c| c.id == id);
        }
        self.clips
            .binary_search_by_key(&id, |c| c.id)
            .ok()
            .map(|ix| &self.clips[ix])
    }

    pub fn media_sources(&self) -> &[MediaSource] {
        &self.media
    }

    pub fn media(&self, id: MediaId) -> Option<&MediaSource> {
        self.media
            .binary_search_by_key(&id, MediaSource::id)
            .ok()
            .map(|ix| &self.media[ix])
    }

    /// Media referenced by active clips, original lanes or frozen tracks, in ID order.
    pub fn media_in_use(&self) -> impl Iterator<Item = &MediaSource> + Clone {
        let takes = self.takes.iter().map(Take::media);
        self.referenced_media(takes.chain(self.mix.frozen_media()))
    }

    /// Media referenced by active clips, in ID order. Take lanes do not play.
    pub fn media_for_playback(&self) -> impl Iterator<Item = &MediaSource> + Clone {
        self.referenced_media(std::iter::empty())
    }

    fn referenced_media(
        &self,
        additional: impl Iterator<Item = MediaId>,
    ) -> impl Iterator<Item = &MediaSource> + Clone {
        Self::referenced(&self.clips, &self.media, additional)
    }

    fn referenced<'a>(
        clips: &'a [Arc<Clip>],
        media: &'a [MediaSource],
        additional: impl Iterator<Item = MediaId>,
    ) -> impl Iterator<Item = &'a MediaSource> + Clone {
        let mut used: Vec<MediaId> = clips
            .iter()
            .filter_map(|clip| match clip.material() {
                Material::Wav(media) => Some(*media),
                Material::Audio(_) | Material::DemoMidi(_) | Material::Midi(_) => None,
            })
            .chain(additional)
            .collect();
        used.sort_unstable();
        used.dedup();
        media
            .iter()
            .filter(move |media| used.binary_search(&media.id()).is_ok())
    }

    pub fn value(&self, p: Param) -> Option<f32> {
        match p {
            Param::Effect { device, parameter } => self
                .mix
                .units
                .get(&device)
                .filter(|unit| unit.key().built_in() == Some(parameter.effect()))?
                .setting(parameter),
            _ => self.mix.values.get(&p).copied(),
        }
    }

    pub fn reset_value(&self, p: Param) -> Option<f32> {
        match p {
            Param::Effect { parameter, .. } => self.value(p).map(|_| parameter.spec().default),
            Param::MasteringTarget => self.mastering().map(|_| DEFAULT_TARGET_LUFS),
            Param::Velocity(ClipId::Project(_)) => self.mix.values.contains_key(&p).then_some(100.),
            Param::Send(source, target) => self
                .channel(source)?
                .sends()
                .iter()
                .find_map(|&(id, initial)| (id == target).then_some(initial)),
            Param::Velocity(_) => self.saved.values.get(&p).copied(),
            _ => self.mix.values.contains_key(&p).then_some(0.),
        }
    }
    pub fn muted(&self, id: ChannelId) -> bool {
        self.mix.muted.contains(&id)
    }
    pub fn any_source_muted(&self) -> bool {
        self.mix.muted.iter().any(|id| id.can_solo())
    }
    pub fn muted_sources(&self) -> Vec<ChannelId> {
        self.switched_sources(&self.mix.muted).collect()
    }
    pub fn solo(&self, id: ChannelId) -> bool {
        self.mix.solo.contains(&id)
    }
    /// Whether the channel stays open while others are soloed.
    pub fn solo_safe(&self, id: ChannelId) -> bool {
        self.mix.solo_safe(id)
    }
    pub fn soloed(&self) -> Vec<ChannelId> {
        self.switched(&self.mix.solo).collect()
    }
    fn switched_sources(&self, switched: &BTreeSet<ChannelId>) -> impl Iterator<Item = ChannelId> {
        self.switched(switched).filter(|id| id.can_solo())
    }
    fn switched(&self, switched: &BTreeSet<ChannelId>) -> impl Iterator<Item = ChannelId> {
        self.channels()
            .iter()
            .map(Channel::id)
            .filter(move |id| switched.contains(id))
    }
    pub fn bypassed(&self, id: ChannelId, d: DeviceId) -> bool {
        self.mix.bypassed.contains(&(id, d))
    }
    pub fn has_inserts(&self) -> bool {
        self.channels().iter().any(|c| !c.inserts().is_empty())
    }
    pub fn active_inserts(&self) -> Vec<(ChannelId, DeviceId)> {
        self.active_insert_ids().collect()
    }
    fn active_insert_ids(&self) -> impl Iterator<Item = (ChannelId, DeviceId)> {
        self.channels().iter().flat_map(move |c| {
            let id = c.id();
            c.inserts()
                .iter()
                .copied()
                .filter(move |&d| !self.bypassed(id, d))
                .map(move |d| (id, d))
        })
    }
    fn switch_state(&self, switch: Switch) -> Option<bool> {
        match switch {
            Switch::Mute(ChannelId::Mastering)
            | Switch::Solo(ChannelId::Mastering)
            | Switch::SoloSafe(ChannelId::Mastering)
            | Switch::Open(ChannelId::Mastering)
            | Switch::Bypass(ChannelId::Mastering, DeviceId::Plugin(effects::MASTERING_LIMITER)) => {
                None
            }
            Switch::Mute(c) if self.channel(c).is_some() => Some(self.muted(c)),
            Switch::Solo(c) if c != ChannelId::Master && self.channel(c).is_some() => {
                Some(self.solo(c))
            }
            Switch::SoloSafe(c) if c != ChannelId::Master && self.channel(c).is_some() => {
                Some(self.solo_safe(c))
            }
            Switch::Open(c) if self.channel(c).is_some() => Some(self.mix.open.contains(&c)),
            Switch::Bypass(c, d) if self.channel(c).is_some_and(|c| c.inserts().contains(&d)) => {
                Some(self.bypassed(c, d))
            }
            _ => None,
        }
    }
    pub fn dirty(&self) -> bool {
        if self.is_demo() {
            self.mix != self.saved
        } else {
            !self.history.is_saved() || self.versions.is_dirty()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PcmFormat {
    U8,
    I16,
    I24,
    I32,
    F32,
}

impl PcmFormat {
    pub const fn bits_per_sample(self) -> u16 {
        match self {
            Self::U8 => 8,
            Self::I16 => 16,
            Self::I24 => 24,
            Self::I32 | Self::F32 => 32,
        }
    }
}

/// Metadata collected by the caller's WAV probe. Its equality and hash are the media fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct SourceInfo {
    canonical_path: PathBuf,
    byte_len: u64,
    modified: SystemTime,
    rate_hz: u32,
    channels: u16,
    total_frames: u64,
    format: PcmFormat,
}

impl SourceInfo {
    pub fn new(
        canonical_path: PathBuf,
        byte_len: u64,
        modified: SystemTime,
        rate_hz: u32,
        channels: u16,
        total_frames: u64,
        format: PcmFormat,
    ) -> Self {
        Self {
            canonical_path,
            byte_len,
            modified,
            rate_hz,
            channels,
            total_frames,
            format,
        }
    }

    pub fn path(&self) -> &Path {
        &self.canonical_path
    }

    pub const fn byte_len(&self) -> u64 {
        self.byte_len
    }

    pub const fn modified(&self) -> SystemTime {
        self.modified
    }

    pub const fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    pub const fn channels(&self) -> u16 {
        self.channels
    }

    pub const fn total_frames(&self) -> u64 {
        self.total_frames
    }

    pub const fn format(&self) -> PcmFormat {
        self.format
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MediaSource {
    id: MediaId,
    file_timing: Option<FileTiming>,
    fingerprint: Arc<SourceInfo>,
    offline: bool,
    /// Foil wrote it for a freeze or bounce, so the project has to keep a copy.
    rendered: bool,
}

pub(crate) struct RecordingRebases<'a>(HashMap<MediaId, HashMap<&'a SourceInfo, Arc<SourceInfo>>>);

impl RecordingRebases<'_> {
    pub(crate) fn replacement(&self, media: &MediaSource) -> Option<&Arc<SourceInfo>> {
        self.0.get(&media.id)?.get(media.fingerprint())
    }

    pub(crate) fn apply(&self, media: &mut MediaSource) -> bool {
        if let Some(verified) = self.replacement(media) {
            media.fingerprint = Arc::clone(verified);
            media.offline = false;
            true
        } else {
            false
        }
    }
}

impl MediaSource {
    pub fn file_timing(&self) -> Option<&FileTiming> {
        self.file_timing.as_ref()
    }

    pub const fn id(&self) -> MediaId {
        self.id
    }

    pub fn fingerprint(&self) -> &SourceInfo {
        &self.fingerprint
    }

    pub const fn is_offline(&self) -> bool {
        self.offline
    }

    /// Whether Foil rendered this file for a freeze or bounce.
    pub const fn is_rendered(&self) -> bool {
        self.rendered
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    SeparateTracks,
    Sequence { target: Option<ChannelId> },
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ImportBatch {
    origin: u64,
    tempos: Vec<Option<TempoRate>>,
    layers: bool,
    base_revision: u64,
    sources: Vec<SourceInfo>,
    at: Time,
    placement: Placement,
}

impl ImportBatch {
    pub fn with_tempos(mut self, values: Vec<Option<TempoRate>>) -> Result<Self, EditError> {
        if values.len() != self.sources.len() {
            return Err(EditError::Invalid);
        }
        self.tempos = values;
        Ok(self)
    }

    pub fn with_layers(mut self, enabled: bool) -> Self {
        self.layers = enabled;
        self
    }

    pub fn new(
        origin: u64,
        base_revision: u64,
        sources: Vec<SourceInfo>,
        at: Time,
        placement: Placement,
    ) -> Self {
        Self {
            origin,
            base_revision,
            sources,
            at,
            placement,
            layers: false,
            tempos: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ImportDelta {
    channel_ix: usize,
    clip_ix: usize,
    media_ix: usize,
    channels: Vec<Channel>,
    clips: Vec<Arc<Clip>>,
    media: Vec<MediaSource>,
    before_end: Time,
    after_end: Time,
}

impl ImportDelta {
    pub(crate) fn rebase_recordings(delta: &mut Arc<Self>, changes: &RecordingRebases<'_>) {
        // A RecordPass can reuse a previously imported media ID.
        if delta
            .media
            .iter()
            .any(|media| changes.replacement(media).is_some())
        {
            for media in &mut Arc::make_mut(delta).media {
                changes.apply(media);
            }
        }
    }

    pub fn channels(&self) -> &[Channel] {
        &self.channels
    }

    pub fn clips(&self) -> &[Arc<Clip>] {
        &self.clips
    }

    pub fn media_sources(&self) -> &[MediaSource] {
        &self.media
    }
}

/// One working revision, including the ID high-water marks of other branches.
#[derive(Debug, Clone)]
struct Base {
    origin: u64,
    revision: u64,
    approval_generation: u64,
    project: Uuid,
    branch: versions::BranchId,
    counters: versions::Counters,
    song: versions::SongSnapshot,
}

impl Base {
    fn read(session: &Session) -> Self {
        Self {
            origin: session.origin(),
            approval_generation: session.approval_generation(),
            revision: session.revision(),
            project: session.versions().project_id(),
            branch: session.versions().active_branch(),
            counters: versions::Counters::read(session),
            song: session.song_snapshot(),
        }
    }

    fn is_current(&self, session: &Session) -> bool {
        self.origin == session.origin()
            && self.revision == session.revision()
            && self.project == session.versions().project_id()
            && self.branch == session.versions().active_branch()
            && self.counters == versions::Counters::read(session)
            && self.song.matches(session)
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    Automation(automation::AutomationEdit),
    Set(Param, f32),
    /// Changes several of one built-in effect's parameters as a single edit.
    SetEffect {
        device: DeviceId,
        values: Vec<(EffectParameter, f32)>,
    },
    SetTempo(u16),
    Timing(Box<timing::TimingEdit>),
    Midi(MidiEdit),
    Approve(proposal::Approval),
    /// Presses M: mutes a channel that is heard, and opens one that mute or solo silences.
    Mute(ChannelId),
    /// Presses S: solos a channel, or takes one that is heard in the solo out of it. On Master it
    /// solos all that is heard, or ends every solo.
    Solo(ChannelId),
    /// Switches whether a channel stays open while others are soloed. A channel that becomes safe
    /// leaves the solo it is in.
    SoloSafe(ChannelId),
    ClearMute,
    ClearSolo,
    Bypass(ChannelId, DeviceId),
    BypassAllInserts,
    SetSwitches(Arc<[Switch]>, bool),
    Routing(RoutingEdit),
    ApplySelected,
    Discard,
    Import(ImportBatch),
    AddAudioTrack,
    RecordPass(RecordedPass),
    RecordCombined(RecordedPass, MidiEdit),
    Comp(CompSelection),
    EditClips(ClipEdit),
    RelinkMedia(MediaRelink),
    /// Freezes, unfreezes or bounces as one edit.
    Print(Box<print::PrintEdit>),
    Undo,
    Redo,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EditError {
    #[error("Invalid song timing: {0}")]
    InvalidTiming(crate::time::TimeError),
    #[error("The song changed. Edit the timing again.")]
    StaleTiming,
    #[error("Choose a valid marker name and a distinct position.")]
    InvalidMarker,
    #[error("Too many simultaneous audio layers on {0:?}. Turn off Play overlaps or move a clip.")]
    TooManyLayers(ChannelId),
    #[error("Clip {0:?} cannot stretch this far. Choose a closer tempo or Follow.")]
    StretchRange(ClipId),
    #[error(
        "The playback speed cannot place the end within one frame. Choose a nearby end or split the clip."
    )]
    FitPrecision,
    #[error(
        "The fade between {0:?} and {1:?} no longer fits. Shorten it before changing the timing."
    )]
    TimingFade(ClipId, ClipId),
    #[error("The limiter at the end of mastering cannot be moved, removed or bypassed.")]
    MasteringLimiter,
    #[error("The project changed. Edit the automation again.")]
    StaleAutomation,
    #[error("Turn off automation read to edit the base value.")]
    AutomationReadOnly,
    #[error("A plug-in can have at most {0} automated parameters.")]
    AutomationLimit(usize),
    #[error("Invalid edit target or value")]
    Invalid,
    #[error("This edit is unavailable")]
    Unavailable,
    #[error("The active mix blocks {0:?}")]
    Blocked(ChangeId),
    #[error("Select at least one WAV file")]
    EmptyImport,
    #[error("The project changed while files were being checked")]
    StaleImport,
    #[error("The selected import track {0:?} is unavailable")]
    InvalidTarget(ChannelId),
    #[error("The import would require {required} source tracks; the limit is {limit}")]
    TrackLimit { required: usize, limit: usize },
    #[error("Unsupported or invalid WAV metadata: {}", .0.display())]
    InvalidSource(std::path::PathBuf),
    #[error("The WAV would extend beyond the supported project length: {}", .0.display())]
    TimeOverflow(std::path::PathBuf),
    #[error("{} overlaps a clip on the target track; import to a new track instead", .0.display())]
    Overlap(std::path::PathBuf),
    #[error("The project changed while recording. The recorded files were not applied.")]
    StaleRecording,
    #[error("Choose at least one audio track to record.")]
    EmptyRecording,
    #[error("The recording track {0:?} is unavailable or selected more than once.")]
    InvalidRecordingTrack(ChannelId),
    #[error("The project changed. Select the take again.")]
    StaleComp,
    #[error("Unlink the tracks before selecting an Original lane.")]
    LinkedOriginal,
    #[error("Take {ordinal} on {track} {reason} for {:.3}–{:.3} s. Shorten the range or unlink the tracks.", .start.seconds(), .end.seconds())]
    LinkedComp {
        track: Arc<str>,
        ordinal: usize,
        start: Time,
        end: Time,
        reason: &'static str,
    },
    #[error("Keep the selection inside the take.")]
    CompBounds,
    #[error("The take is missing. Locate its source before editing the comp.")]
    OfflineTake,
    #[error("The project changed. Select the clips again.")]
    StaleClipEdit,
    #[error("The project changed. Prepare the MIDI edit again.")]
    StaleMidiEdit,
    #[error("The project or proposal changed. Compare the changes again.")]
    StaleProposal,
    #[error("The current permissions or mix do not allow this proposal.")]
    ProposalPermission,
    #[error("A proposed change or its MIDI control effect goes outside the approved range.")]
    ProposalBounds,
    #[error("A proposed change would affect locked music.")]
    ProposalLocked,
    #[error("Invalid MIDI event, clip, track, or tempo")]
    InvalidMidi,
    #[error("MIDI clips on the same track must not overlap")]
    MidiOverlap,
    #[error("The project changed. Prepare the routing edit again.")]
    StaleRouting,
    #[error("The routing channel {0:?} is unavailable.")]
    RoutingChannel(ChannelId),
    #[error("The insert is no longer on the selected channel.")]
    RoutingDevice,
    #[error("Choose an existing insert position in this channel.")]
    RoutingIndex,
    #[error("Invalid Audio Unit identity or display name.")]
    InvalidPlugin,
    #[error("The Audio Unit document state exceeds the supported size.")]
    PluginStateSize,
    #[error("The project can contain at most {0} FX returns.")]
    ReturnLimit(usize),
    #[error("That connection would create a feedback loop.")]
    RoutingCycle,
    #[error("The project can contain at most {0} groups.")]
    GroupLimit(usize),
    #[error("Choose Master or an existing group as the output.")]
    InvalidOutput,
    #[error("Sends must connect an existing track or group to an existing FX return.")]
    InvalidSend,
    #[error(
        "Choose another existing channel as the sidechain of a compressor, gate, EQ or plug-in."
    )]
    InvalidSidechain,
    #[error("These channels are already connected.")]
    DuplicateSend,
    #[error("The send is no longer connected.")]
    MissingSend,
    #[error("The project changed. Locate the files again.")]
    StaleRelink,
    #[error("{} has a different length, sample rate or channel count than the original", .0.display())]
    MediaMismatch(PathBuf),
    #[error("Copied audio is unavailable. Restore the import or copy again.")]
    ClipboardUnavailable,
    #[error("Select audio clips or a range containing audio.")]
    EmptySelection,
    #[error("Choose existing audio tracks with room for the selection.")]
    TrackBounds,
    #[error("Keep the clip inside the source and after project start.")]
    ClipBounds,
    #[error("The two fades must fit inside the WAV clip.")]
    FadeBounds,
    #[error("Choose two touching WAV clips on the same track.")]
    CrossfadeBoundary,
    #[error("The crossfade can be at most {:.3} ms at this boundary.", .maximum.seconds() * 1000.0)]
    CrossfadeLimit { maximum: Time },
    #[error(
        "This track mixes mono and stereo clips. Select clips with the same number of channels, or put them on separate tracks."
    )]
    MixedPrintChannels(ChannelId),
    #[error("Select the intervening clips and both sides of crossfades.")]
    SplitPrintSelection(ChannelId),
    #[error("Some of the selected parts are muted. Unmute them before bouncing.")]
    MutedPart(ChannelId),
    #[error(
        "This instrument feeds a pre-fader send or a sidechain, which its bounced parts could not. Bounce the track to a new track instead."
    )]
    PrintSends(ChannelId),
    #[error("The song changed. Render again.")]
    StalePrint,
    #[error("This track is frozen. Unfreeze it to change its instrument, inserts or takes.")]
    FrozenTrack(ChannelId),
    #[error("The original of a frozen track needs this channel. Unfreeze that track first.")]
    PrintDependency(ChannelId),
    #[error(
        "Clips on different tracks share the takes of this track. Keep the clips of a take on its own track before freezing."
    )]
    SharedTakes(ChannelId),
    #[error(
        "The original audio of this track is missing. Locate it from the Project menu before unfreezing."
    )]
    OfflineOriginal(ChannelId),
    #[error("The project has exhausted its edit identifiers")]
    Exhausted,
}
impl Session {
    pub const fn origin(&self) -> u64 {
        self.origin
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub const fn structure_revision(&self) -> u64 {
        self.structure_revision
    }

    /// Moves verified recording references without creating a musical edit or changing the save point.
    pub fn rebase_recordings(&mut self, changes: &[(MediaId, SourceInfo, SourceInfo)]) {
        let changes = RecordingRebases::new(changes);
        if changes.0.is_empty() {
            return;
        }
        let mut changed = false;
        for &id in changes.0.keys() {
            if let Ok(ix) = self.media.binary_search_by_key(&id, MediaSource::id)
                && changes.replacement(&self.media[ix]).is_some()
            {
                changed |= changes.apply(&mut Arc::make_mut(&mut self.media)[ix]);
            }
        }
        if changed {
            self.structure_revision += 1;
        }
        self.history.rebase_recordings(&changes);
        self.versions.rebase_recordings(&changes);
    }

    pub fn automation(&self, id: ChangeId) -> Option<Automation> {
        self.mix.eq.get(&id).copied()
    }
    pub fn has_solo(&self) -> bool {
        !self.mix.solo.is_empty()
    }
    /// Whether the channel is open in the current mix, independent of demo inserts.
    pub fn is_audible(&self, id: ChannelId) -> bool {
        self.channel(id).is_some() && self.route_gate(id).is_none()
    }
    /// The gate of the channel alone, so meters stay pre-Master. A member of a muted group stays
    /// open: the group can still be the key of a sidechain.
    pub fn source_audible(&self, id: ChannelId) -> bool {
        self.channel(id).is_some() && self.source_gate(id).is_none()
    }

    /// Whether mute or solo silences the channel, its sends included. A muted group silences
    /// what plays into it, except for channels opened by hand and for solo safe ones while
    /// something is soloed.
    pub fn silenced(&self, id: ChannelId) -> bool {
        self.source_gate(id).is_some()
            || !self.mix.open.contains(&id)
                && !(self.has_solo() && self.solo_safe(id))
                && self.in_muted_group(id)
    }

    fn mute_holds(&self, id: ChannelId) -> bool {
        self.muted(id) && !self.opened_by_solo(id)
    }

    fn in_muted_group(&self, id: ChannelId) -> bool {
        output_groups(&self.channels, id).any(|group| self.mute_holds(group))
    }

    /// What plays through the group, directly or through other groups.
    fn members(&self, group: ChannelId) -> impl Iterator<Item = ChannelId> {
        self.channels
            .iter()
            .map(Channel::id)
            .filter(move |&id| output_groups(&self.channels, id).any(|output| output == group))
    }

    /// Whether anything but `except` still plays into the group.
    fn plays(&self, group: ChannelId, except: ChannelId) -> bool {
        self.channels
            .iter()
            .filter(|channel| channel.output() == group && channel.id != except)
            .any(|channel| {
                !self.mute_holds(channel.id)
                    && (!channel.id.is_group() || self.plays(channel.id, except))
            })
    }

    /// The switches that pressing M changes, with what they become.
    fn press_mute(&self, id: ChannelId) -> Vec<(Switch, bool)> {
        let open = |id: &ChannelId| self.mix.open.contains(id);
        let mut changes = Vec::new();
        if !self.silenced(id) {
            changes.extend(self.solos_through(id).map(|id| (Switch::Solo(id), false)));
            if open(&id) && output_groups(&self.channels, id).any(|group| self.muted(group)) {
                changes.push((Switch::Open(id), false));
            } else if !self.muted(id) {
                changes.push((Switch::Mute(id), true));
            }
            changes.extend(
                output_groups(&self.channels, id)
                    .filter(|&group| self.solo(group) && !self.plays(group, id))
                    .map(|group| (Switch::Solo(group), false)),
            );
        } else {
            if self.muted(id) {
                changes.push((Switch::Mute(id), false));
            }
            if self.has_solo() && !self.in_solo(id) {
                changes.push((Switch::Solo(id), true));
            } else if self.in_muted_group(id) {
                let closed = std::iter::once(id)
                    .chain(self.members(id))
                    .filter(|id| !open(id));
                changes.extend(closed.map(|id| (Switch::Open(id), true)));
                return changes;
            }
        }
        // A group that is muted or opened starts over with its members.
        let opened = self.members(id).filter(open);
        changes.extend(opened.map(|id| (Switch::Open(id), false)));
        changes
    }

    /// Whether something is soloed and the channel is heard with it, beyond its sends.
    pub fn heard_in_solo(&self, id: ChannelId) -> bool {
        self.has_solo() && !self.silenced(id) && !self.send_only(id)
    }

    /// Whether solo leaves only the sends of the channel, because one feeds a soloed return.
    pub fn send_only(&self, id: ChannelId) -> bool {
        self.has_solo()
            && !self.muted(id)
            && !self.opened_by_solo(id)
            && !self.in_solo(id)
            && self.feeds_solo(id)
    }

    /// Whether a group the channel plays through is soloed or feeds a soloed return.
    fn in_solo(&self, id: ChannelId) -> bool {
        output_groups(&self.channels, id).any(|group| self.solo(group) || self.send_only(group))
    }

    fn feeds_solo(&self, id: ChannelId) -> bool {
        self.channel(id).is_some_and(|channel| {
            channel.sends().iter().any(|&(target, _)| {
                (self.solo(target)
                    || output_groups(&self.channels, target).any(|group| self.solo(group)))
                    && self.send_mode(id, target).is_none_or(|mode| mode.enabled)
            })
        })
    }

    /// The switches that pressing S changes, with what they become.
    fn press_solo(&self, id: ChannelId) -> Vec<(Switch, bool)> {
        if id == ChannelId::Master && !self.has_solo() {
            return self
                .channels
                .iter()
                .filter(|channel| channel.output() == id && channel.id != id)
                .map(Channel::id)
                .filter(|&id| !self.silenced(id) && (!id.is_group() || self.plays(id, id)))
                .map(|id| (Switch::Solo(id), true))
                .collect();
        }
        if !self.heard_in_solo(id) {
            return vec![(Switch::Solo(id), true)];
        }
        let mut changes: Vec<_> = self
            .solos_through(id)
            .map(|id| (Switch::Solo(id), false))
            .collect();
        changes.extend(self.leave_soloed_groups(id));
        changes
    }

    /// The switches that solo safe changes, with what they become.
    fn press_solo_safe(&self, id: ChannelId) -> Vec<(Switch, bool)> {
        let on = !self.solo_safe(id);
        let mut changes = Vec::new();
        if on && self.heard_in_solo(id) {
            changes.extend(self.solo(id).then_some((Switch::Solo(id), false)));
            changes.extend(self.leave_soloed_groups(id));
        }
        changes.push((Switch::SoloSafe(id), on));
        changes
    }

    /// Takes the channel out of the groups that are soloed around it. Each hands its solo to what
    /// else it lets be heard.
    fn leave_soloed_groups(&self, id: ChannelId) -> Vec<(Switch, bool)> {
        let mut changes = Vec::new();
        let soloed = output_groups(&self.channels, id)
            .filter(|&group| self.solo(group))
            .count();
        let (mut child, mut left) = (id, soloed);
        for group in output_groups(&self.channels, id) {
            if left == 0 {
                break;
            }
            let others = self
                .channels
                .iter()
                .filter(|channel| channel.output() == group && channel.id != child)
                .map(Channel::id)
                .filter(|&other| {
                    !self.solo(other)
                        && self.heard_in_solo(other)
                        && (!other.is_group() || self.plays(other, id))
                });
            changes.extend(others.map(|other| (Switch::Solo(other), true)));
            if self.solo(group) {
                changes.push((Switch::Solo(group), false));
                left -= 1;
            }
            child = group;
        }
        changes
    }

    /// Solo opens the soloed channels, the groups they play through, everything solo safe and
    /// Master, even if they are muted.
    fn opened_by_solo(&self, id: ChannelId) -> bool {
        self.has_solo() && (self.solo_safe(id) || self.solos_through(id).next().is_some())
    }

    fn solos_through(&self, id: ChannelId) -> impl Iterator<Item = ChannelId> {
        self.mix.solo.iter().copied().filter(move |&solo| {
            id == ChannelId::Master
                || solo == id
                || output_groups(&self.channels, solo).any(|group| group == id)
        })
    }

    fn source_gate(&self, id: ChannelId) -> Option<Block> {
        if self.opened_by_solo(id) {
            None
        } else if self.muted(id) {
            Some(Block::ChannelMuted)
        } else if self.has_solo() && !self.in_solo(id) && !self.feeds_solo(id) {
            Some(Block::OtherSolo)
        } else {
            None
        }
    }

    pub(crate) fn route_gate(&self, id: ChannelId) -> Option<Block> {
        for id in std::iter::once(id).chain(output_groups(&self.channels, id)) {
            if let Some(block) = self.source_gate(id) {
                return Some(block);
            }
            if self.send_only(id) {
                return None;
            }
        }
        self.mute_holds(ChannelId::Master)
            .then_some(Block::MasterMuted)
    }

    pub fn history(&self) -> &History {
        &self.history
    }
    pub fn execute(&mut self, command: Command) -> Result<(), EditError> {
        use Command::*;
        let edit = match command {
            Automation(edit) => {
                let Some(delta) = self.prepare_automation(&edit)? else {
                    return Ok(());
                };
                Edit::Automation(delta)
            }
            Set(Param::Plugin { .. }, _) => return Err(EditError::Invalid),
            Set(Param::Effect { device, parameter }, value) => {
                let device = DeviceId::Plugin(device);
                let Some(delta) = self.prepare_effect(device, &[(parameter, value)])? else {
                    return Ok(());
                };
                Edit::Effect(Arc::new(delta))
            }
            SetEffect { device, values } => {
                let Some(delta) = self.prepare_effect(device, &values)? else {
                    return Ok(());
                };
                Edit::Effect(Arc::new(delta))
            }
            Set(param, after) => {
                if self
                    .envelope(param)
                    .is_some_and(automation::Envelope::enabled)
                {
                    return Err(EditError::AutomationReadOnly);
                }
                if !param.accepts(after) {
                    return Err(EditError::Invalid);
                }
                let before = self.value(param).ok_or(EditError::Invalid)?;
                if before == after {
                    return Ok(());
                }
                Edit::Value {
                    param,
                    before,
                    after,
                }
            }
            SetTempo(bpm) => {
                let edit = timing::TimingEdit::initial(self, bpm)?;
                return self.apply_timing(edit);
            }
            Timing(edit) => return self.apply_timing(*edit),
            Midi(batch) => {
                let delta = self.preview_midi(&batch)?;
                if delta.is_empty() {
                    return Ok(());
                }
                Edit::Midi(Arc::new(delta))
            }
            Approve(approval) => Edit::Approved(Arc::new(self.prepare_approved(&approval)?)),
            Mute(channel) => {
                let switch = Switch::Mute(channel);
                self.switch_state(switch).ok_or(EditError::Invalid)?;
                let on = !self.silenced(channel);
                match pressed(switch, on, self.press_mute(channel)) {
                    Some(edit) => edit,
                    None => return Ok(()),
                }
            }
            Solo(ChannelId::Mastering) => return Err(EditError::Invalid),
            Solo(channel) => {
                let switch = Switch::Solo(channel);
                self.channel(channel).ok_or(EditError::Invalid)?;
                let on = !self.heard_in_solo(channel);
                match pressed(switch, on, self.press_solo(channel)) {
                    Some(edit) => edit,
                    None => return Ok(()),
                }
            }
            SoloSafe(channel) => {
                let switch = Switch::SoloSafe(channel);
                let before = self.switch_state(switch).ok_or(EditError::Invalid)?;
                match pressed(switch, !before, self.press_solo_safe(channel)) {
                    Some(edit) => edit,
                    None => return Ok(()),
                }
            }
            Bypass(ChannelId::Mastering, DeviceId::Plugin(effects::MASTERING_LIMITER)) => {
                return Err(EditError::MasteringLimiter);
            }
            Bypass(channel, device) => {
                let switch = Switch::Bypass(channel, device);
                let before = self.switch_state(switch).ok_or(EditError::Invalid)?;
                Edit::Toggle { switch, before }
            }
            ClearMute => {
                let switches: Vec<_> = self
                    .switched_sources(&self.mix.muted)
                    .map(Switch::Mute)
                    .collect();
                return self.execute_switches(switches, false);
            }
            ClearSolo => {
                let switches: Vec<_> = self.switched(&self.mix.solo).map(Switch::Solo).collect();
                return self.execute_switches(switches, false);
            }
            BypassAllInserts => {
                let switches: Vec<_> = self
                    .active_insert_ids()
                    .map(|(c, d)| Switch::Bypass(c, d))
                    .collect();
                return self.execute_switches(switches, true);
            }
            SetSwitches(switches, on) => {
                let mut seen = HashSet::new();
                let mut changes =
                    |switch| self.switch_state(switch) == Some(!on) && seen.insert(switch);
                let mut remaining = switches.iter().copied();
                // Reuse the supplied slice when every switch changes.
                if let Some(first_skipped) = remaining.position(|switch| !changes(switch)) {
                    let switches: Vec<_> = switches[..first_skipped]
                        .iter()
                        .copied()
                        .chain(remaining.filter(|&switch| changes(switch)))
                        .collect();
                    return self.execute_switches(switches, on);
                }
                return self.execute_switches(switches, on);
            }
            Routing(edit) => {
                let Some(delta) = self.prepare_routing(edit)? else {
                    return Ok(());
                };
                Edit::Routing(Arc::new(delta))
            }
            Import(batch) => Edit::Import(Arc::new(self.prepare_import(batch)?)),
            AddAudioTrack => Edit::AddAudioTrack(Arc::new(self.prepare_audio_track()?)),
            RecordPass(pass) => Edit::RecordPass(Arc::new(self.prepare_record_pass(pass)?)),
            RecordCombined(wav, midi) => {
                if !midi.is_record_pass() {
                    return Err(EditError::InvalidMidi);
                }
                let wav = self.prepare_record_pass(wav)?;
                let (next_clip, next_take) = wav.next_record_ids(self);
                let midi = self.prepare_midi(&midi, next_clip, next_take)?;
                if midi.is_empty() {
                    Edit::RecordPass(Arc::new(wav))
                } else {
                    Edit::RecordCombined(Arc::new(wav), Arc::new(midi))
                }
            }
            Comp(selection) => {
                let Some(delta) = self.prepare_comp(&selection)? else {
                    return Ok(());
                };
                Edit::Comp(Arc::new(delta))
            }
            EditClips(edit) => {
                let Some(delta) = self.prepare_clip_edit(edit)? else {
                    return Ok(());
                };
                Edit::Clips(Arc::new(delta))
            }
            RelinkMedia(relink) => {
                let Some(delta) = self.prepare_relink(relink)? else {
                    return Ok(());
                };
                Edit::Relink(Arc::new(delta))
            }
            Print(edit) => {
                let delta = self.prepare_print(*edit)?;
                if delta.is_empty() {
                    return Ok(());
                }
                Edit::Print(delta)
            }
            Undo | Redo => {
                let revision = self.revision.checked_add(1).ok_or(EditError::Exhausted)?;
                let forward = matches!(command, Redo);
                let edit = self.history.step(forward).ok_or(EditError::Unavailable)?;
                self.write(&edit, forward);
                self.revision = revision;
                return Ok(());
            }
            ApplySelected | Discard => {
                // Eligibility depends on the path and the base revision, never the playhead.
                let review = self.review(RANGE.start).ok_or(EditError::Unavailable)?;
                let apply = matches!(command, ApplySelected);
                if apply && !review.can_apply {
                    return Err(review
                        .rows
                        .iter()
                        .find(|r| r.status == Status::Pending && r.checked && r.block.is_some())
                        .map_or(EditError::Unavailable, |r| EditError::Blocked(r.id)));
                }
                if review.pending == 0 {
                    return Err(EditError::Unavailable);
                }
                let changes = review.rows.map(|r| {
                    (r.status == Status::Pending && (!apply || r.checked)).then(|| DecisionEdit {
                        id: r.id,
                        before: Decision {
                            status: r.status,
                            checked: r.checked,
                        },
                        original: self.automation(r.id),
                        proposal: r.proposed,
                    })
                });
                Edit::Batch {
                    status: if apply {
                        Status::Applied
                    } else {
                        Status::Discarded
                    },
                    changes,
                }
            }
        };
        self.push_edit(edit)
    }
    /// All values apply or none do. `None` if nothing would change.
    fn prepare_effect(
        &self,
        device: DeviceId,
        values: &[(EffectParameter, f32)],
    ) -> Result<Option<EffectDelta>, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        let DeviceId::Plugin(id) = device else {
            return Err(EditError::Invalid);
        };
        let unit = self.mix.units.get(&id).ok_or(EditError::Invalid)?;
        let effect = unit.key().built_in().ok_or(EditError::Invalid)?;
        let channel = self
            .channels
            .iter()
            .chain(self.mastering())
            .find(|channel| channel.inserts.contains(&device))
            .ok_or(EditError::Invalid)?
            .id;
        for (ix, &(parameter, value)) in values.iter().enumerate() {
            if parameter.effect() != effect
                || !parameter.accepts(value)
                || values[..ix].iter().any(|&(other, _)| other == parameter)
            {
                return Err(EditError::Invalid);
            }
        }
        if values.iter().any(|&(parameter, _)| {
            self.envelope(Param::Effect {
                device: id,
                parameter,
            })
            .is_some_and(automation::Envelope::enabled)
        }) {
            return Err(EditError::AutomationReadOnly);
        }
        let mut next = None;
        for &(parameter, value) in values {
            if unit.setting(parameter) != Some(value) {
                next.get_or_insert_with(|| unit.clone())
                    .set_setting(parameter, value);
            }
        }
        Ok(next.map(|next| EffectDelta {
            device,
            channel,
            effect,
            before: Arc::clone(unit.own()),
            after: Arc::clone(next.own()),
        }))
    }
    fn execute_switches(
        &mut self,
        switches: impl AsRef<[Switch]> + Into<Arc<[Switch]>>,
        on: bool,
    ) -> Result<(), EditError> {
        if switches.as_ref().is_empty() {
            return Ok(());
        }
        self.push_edit(Edit::Switches {
            switches: switches.into(),
            on,
        })
    }
    fn push_edit(&mut self, edit: Edit) -> Result<(), EditError> {
        let revision = self.revision.checked_add(1).ok_or(EditError::Exhausted)?;
        self.write(&edit, true);
        self.history.push(edit);
        self.revision = revision;
        Ok(())
    }
    fn write(&mut self, edit: &Edit, forward: bool) {
        fn set_switch(mix: &mut Mix, switch: Switch, on: bool) {
            fn set<T: Ord>(set: &mut BTreeSet<T>, key: T, on: bool) {
                if on {
                    set.insert(key);
                } else {
                    set.remove(&key);
                }
            }
            match switch {
                Switch::Mute(c) => set(&mut mix.muted, c, on),
                Switch::Solo(c) => set(&mut mix.solo, c, on),
                Switch::SoloSafe(c) => mix.set_solo_safe(c, on),
                Switch::Open(c) => set(&mut mix.open, c, on),
                Switch::Bypass(c, d) => set(&mut mix.bypassed, (c, d), on),
            }
        }

        match edit {
            Edit::Value {
                param,
                before,
                after,
            } => {
                Arc::make_mut(&mut self.mix)
                    .values
                    .insert(*param, if forward { *after } else { *before });
                if let Param::Velocity(id) = *param
                    && matches!(id, ClipId::Project(_))
                {
                    self.structure_revision += 1;
                }
            }
            Edit::Toggle { switch, before } => {
                set_switch(Arc::make_mut(&mut self.mix), *switch, forward != *before);
            }
            Edit::Press { changes, .. } => {
                let mix = Arc::make_mut(&mut self.mix);
                for &(switch, on) in changes.iter() {
                    set_switch(mix, switch, forward == on);
                }
            }
            Edit::Switches { switches, on } => {
                let mix = Arc::make_mut(&mut self.mix);
                for &switch in switches.iter() {
                    set_switch(mix, switch, forward == *on);
                }
            }
            Edit::Batch { status, changes } => {
                for e in changes.iter().flatten() {
                    if let Some(proposal) = self.proposal_mut(e.id) {
                        proposal.decision = if forward {
                            Decision {
                                status: *status,
                                checked: false,
                            }
                        } else {
                            e.before
                        };
                    }
                    if *status == Status::Applied {
                        if let Some(value) = if forward {
                            Some(e.proposal)
                        } else {
                            e.original
                        } {
                            Arc::make_mut(&mut self.mix).eq.insert(e.id, value);
                        } else {
                            Arc::make_mut(&mut self.mix).eq.remove(&e.id);
                        }
                    }
                }
            }
            Edit::Markers(delta) => self.markers.clone_from(delta.song(forward).markers()),
            Edit::AudioTiming(delta)
                if delta.action() == timing::TimingAction::StretchNewTracks =>
            {
                self.stretch_new_tracks = delta.song(forward).stretch_new_tracks();
            }
            Edit::Tempo(delta) | Edit::AudioTiming(delta) => {
                self.install_song(delta.song(forward));
                self.structure_revision += 1;
            }
            Edit::Midi(delta) => {
                self.write_midi(delta, forward);
                self.structure_revision += 1;
            }
            Edit::Approved(delta) => {
                self.write_approved(delta, forward);
                // The edits of a mix count their own changes to the structure.
                if delta.midi().is_some() {
                    self.structure_revision += 1;
                }
            }
            Edit::Import(delta) => {
                self.write_import(delta, forward);
                self.structure_revision += 1;
            }
            Edit::AddAudioTrack(channel) => {
                self.write_audio_track(channel, forward);
                self.structure_revision += 1;
            }
            Edit::RecordPass(delta) | Edit::Comp(delta) => {
                self.write_record_delta(delta, forward);
                self.structure_revision += 1;
            }
            Edit::RecordCombined(wav, midi) => {
                self.write_record_delta(wav, forward);
                self.write_midi(midi, forward);
                // Each delta independently describes a change to the same base.
                self.end_time = self
                    .clips
                    .iter()
                    .filter_map(|clip| clip.time_range())
                    .map(|time| time.end)
                    .max()
                    .unwrap_or(Time::ZERO);
                self.structure_revision += 1;
            }
            Edit::Clips(delta) => {
                self.write_clips(delta, forward);
                self.structure_revision += 1;
            }
            Edit::Relink(delta) => {
                self.write_relink(delta, forward);
                self.structure_revision += 1;
            }
            Edit::Automation(delta) => self.write_automation(delta, forward),
            // The running graph takes new values, so the structure does not change.
            Edit::Effect(delta) => {
                let DeviceId::Plugin(id) = delta.device else {
                    unreachable!("built-in effects are plug-in devices");
                };
                let values = if forward { &delta.after } else { &delta.before };
                let unit = Arc::make_mut(&mut self.mix)
                    .units
                    .get_mut(&id)
                    .expect("registered built-in effect");
                *unit = unit.clone().with_own(Arc::clone(values));
            }
            Edit::Routing(delta) => self.write_routing(delta, forward),
            Edit::Restore(delta) => {
                self.install_song(delta.song(forward));
                self.structure_revision += 1;
            }
            Edit::Print(delta) => {
                self.install_song(delta.song(forward));
                self.structure_revision += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(session: &Session) -> review::ReviewState {
        session.review(18.).expect("demo review")
    }

    #[test]
    fn wav_source_bounds_preserve_partial_native_frames() {
        for (rate_hz, frame_ticks) in [(44_100, 640), (48_000, 588)] {
            let half_frame = Time::from_ticks(frame_ticks / 2);
            let one_frame = Time::from_ticks(frame_ticks);
            let one_and_a_half_frames = Time::from_ticks(frame_ticks * 3 / 2);
            let map = TempoMap::audio();
            let placement = AudioPlacement::at(
                half_frame..one_and_a_half_frames,
                Time::ZERO,
                AudioTempo::Fixed,
                &map,
            )
            .unwrap();
            let mut clip = Clip {
                id: ClipId::Project(1),
                channel: ChannelId::Track(1),
                name: Arc::from("WAV"),
                span: ClipSpan::Wav {
                    time: Time::ZERO..one_frame,
                    layer: 0,
                    warp: AudioWarp::new(&placement, AudioTempo::Fixed, None, &map).unwrap(),
                    placement,
                    rate_hz,
                    take: None,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                },
                material: Material::Wav(MediaId(1)),
                volume: Vec::new(),
                muted: false,
            };
            assert_eq!(
                clip.source_time_range(),
                Some(half_frame..one_and_a_half_frames)
            );
            assert_eq!(clip.source_frame_bounds(), Some(0.5..1.5));
            assert_eq!(clip.source_frames(), Some(0..2));

            let placement = AudioPlacement::at(
                half_frame..one_frame,
                Time::from_ticks(319),
                AudioTempo::Fixed,
                &map,
            )
            .unwrap();
            clip.span = ClipSpan::Wav {
                time: Time::from_ticks(319)..Time::from_ticks(319 + frame_ticks / 2),
                layer: 0,
                warp: AudioWarp::new(&placement, AudioTempo::Fixed, None, &map).unwrap(),
                placement,
                rate_hz,
                take: None,
                fade_in_ticks: 0,
                fade_out_ticks: 0,
            };
            assert_eq!(clip.source_time_range(), Some(half_frame..one_frame));
            assert_eq!(clip.source_frame_bounds(), Some(0.5..1.0));
            assert_eq!(clip.source_frames(), Some(0..1));
        }
    }

    #[test]
    fn partial_approval_and_discard_share_history() {
        use Command::*;
        let mut s = Session::demo();
        let gain = Param::Gain(ChannelId::Vocal);
        s.set_preview(false);
        assert_eq!(review(&s).selected, 1);
        assert!(!s.dirty());
        s.execute(Set(gain, -4.)).unwrap();
        s.execute(ApplySelected).unwrap();
        let r = review(&s);
        assert_eq!((r.selected, r.pending), (0, 1));
        assert_eq!(s.automation(ChangeId::VocalEq).unwrap().db, -1.5);
        assert!(s.automation(ChangeId::PianoEq).is_none());
        s.execute(Discard).unwrap();
        assert_eq!(review(&s).pending, 0);
        s.execute(Undo).unwrap();
        assert_eq!(review(&s).pending, 1);
        s.set_checked(ChangeId::PianoEq, true);
        s.execute(Undo).unwrap();
        assert_eq!(review(&s).selected, 2);
        assert_eq!(s.value(gain), Some(-4.));
        s.execute(Undo).unwrap();
        assert!(!s.dirty());
        assert!(!review(&s).preview);
        s.execute(Redo).unwrap();
        for value in [f32::NAN, 7., f32::INFINITY] {
            assert!(s.execute(Set(gain, value)).is_err());
        }
        s.execute(Set(gain, -4.)).unwrap();
        assert_eq!(s.history().future().len(), 2);
        s.execute(Set(gain, -3.)).unwrap();
        assert!(s.execute(Redo).is_err());
    }
    #[test]
    fn batch_is_atomic_and_discard_is_not_dirty() {
        use Command::*;
        let mut s = Session::demo();
        s.execute(Discard).unwrap();
        assert!(!s.dirty());
        s.execute(Undo).unwrap();
        s.set_checked(ChangeId::PianoEq, true);
        s.execute(ApplySelected).unwrap();
        assert_eq!(s.mix.eq.len(), 2);
        s.execute(Undo).unwrap();
        assert!(!s.dirty());
        assert_eq!(review(&s).selected, 2);
        s.execute(Redo).unwrap();
        assert_eq!(review(&s).pending, 0);
    }
    #[test]
    fn captured_mix_and_clip_defaults() {
        let s = Session::demo();
        assert!(!s.dirty());
        assert_eq!(
            s.channel(ChannelId::Vocal).expect("demo Vocal").levels(),
            [Some(-6.2), Some(-8.2)]
        );
        for id in [ChannelId::Harmony, ChannelId::Strings] {
            assert_eq!(s.channel(id).expect("demo channel").levels(), [None, None]);
        }
        assert_eq!(s.value(Param::Gain(ChannelId::Vocal)), Some(-2.4));
        assert_eq!(
            s.value(Param::Send(ChannelId::Vocal, ChannelId::Delay)),
            Some(-18.)
        );
        assert_eq!(s.value(Param::Velocity(ClipId::Piano)), Some(100.));
        let take = s.clip(ClipId::Take3).expect("demo take");
        assert_eq!(take.beat_range(s.tempo()), RANGE);
        assert_eq!(s.value(take.param()), Some(0.));
    }
}
