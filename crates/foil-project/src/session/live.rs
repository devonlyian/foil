//! A live set: an ordered list of backing tracks, each with its own vocal preset, and one shared
//! talk preset.
//!
//! It is a document of its own and no part of a [`Session`]. Nothing about devices, hosts,
//! selection or playback belongs here. [`LiveSet::execute`] is the only way to change one.

use std::{collections::BTreeSet, fmt, ops::Range, str::FromStr, sync::Arc};

use thiserror::Error;
use uuid::Uuid;

use super::{
    effects::BuiltInEffect,
    routing::{PluginKey, PluginState, SEND_SILENCE_DB},
    versions,
};
use crate::time::{TICKS_PER_SECOND, Time};

mod beats;
mod pitch;
pub use pitch::*;
#[cfg(test)]
mod tests;

pub use beats::{BeatMap, MAX_BEATS, Meter};

pub const MAX_SONGS: usize = 256;
pub const MAX_SCENES: usize = 32;
pub const MAX_INSERTS: usize = 8;
pub const MAX_EXTERNAL_INSERTS: usize = 5;
pub const MAX_NAME_CHARS: usize = 80;
pub const MAX_TRANSPOSE: i8 = 6;
pub const MAX_MEDIA_SECONDS: u64 = 20 * 60;
pub const MIN_GAIN_DB: f32 = -48.;
pub const MAX_GAIN_DB: f32 = 6.;
pub const MAX_SEND_DB: f32 = 0.;
pub const DEFAULT_SCENE_NAME: &str = "Default / 기본";
/// The shortest A–B repeat.
const MIN_LOOP_TICKS: u64 = TICKS_PER_SECOND / 10;

const EQ_PHASE: u64 = 1;
const GATE_LOOK_AHEAD: u64 = 7;
const REVERB_MIX: u64 = 7;
const DELAY_MIX: u64 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum LiveError {
    #[error("This live set is read-only; save it under another name to change it")]
    ReadOnly,
    #[error("Names need 1 to 80 characters and no control characters")]
    InvalidName,
    #[error("Unsupported or inconsistent backing track")]
    InvalidMedia,
    #[error("Invalid beat grid")]
    InvalidBeatMap,
    #[error("Choose another downbeat before deleting this one")]
    DownbeatRemoval,
    #[error("Invalid vocal preset")]
    InvalidPreset,
    #[error("Invalid scene")]
    InvalidScene,
    #[error("This effect cannot be used here")]
    InvalidSlot,
    #[error("Transpose is limited to 6 semitones either way")]
    InvalidTranspose,
    #[error("A repeat needs at least 100 ms inside the song")]
    InvalidLoop,
    #[error("The live set limit was reached")]
    Limit,
    #[error("An identifier is used twice")]
    DuplicateId,
    #[error("The song is not in this live set")]
    UnknownSong,
    #[error("The backing track is not in this live set")]
    UnknownMedia,
}

macro_rules! uuid_id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub Uuid);

        impl $name {
            /// A new random identifier.
            #[expect(clippy::new_without_default, reason = "every call makes another one")]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }
    };
}
uuid_id!(SongId);
uuid_id!(SceneId);
uuid_id!(SlotId);

/// SHA-256 of a backing file. Its text form is 64 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MediaDigest(pub [u8; 32]);

impl fmt::Display for MediaDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for MediaDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for MediaDigest {
    type Err = LiveError;

    fn from_str(text: &str) -> Result<Self, LiveError> {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(LiveError::InvalidMedia),
        };
        let mut digest = [0; 32];
        if text.len() != 64 {
            return Err(LiveError::InvalidMedia);
        }
        for (byte, pair) in digest.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
            *byte = digit(pair[0])? << 4 | digit(pair[1])?;
        }
        Ok(Self(digest))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Wav,
    Mp3,
    Flac,
}

impl MediaKind {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyMode {
    Major,
    Minor,
}

/// The key of the original recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SongKey {
    /// Pitch class counted from C, below 12.
    pub root: u8,
    pub mode: KeyMode,
    /// `false` once the user has chosen it.
    pub estimated: bool,
}

impl SongKey {
    pub fn transposed(self, semitones: i8) -> Self {
        let root = (i16::from(self.root) + i16::from(semitones)).rem_euclid(12);
        Self {
            root: root as u8,
            ..self
        }
    }
}

/// What is known about a backing track. Songs with the same file share it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Analysis {
    pub key: Option<SongKey>,
    pub beats: Option<BeatMap>,
}

/// A copied backing file and its analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveMedia {
    digest: MediaDigest,
    kind: MediaKind,
    rate_hz: u32,
    frames: u64,
    duration: Time,
    analysis: Analysis,
}

impl LiveMedia {
    pub fn new(
        digest: MediaDigest,
        kind: MediaKind,
        rate_hz: u32,
        frames: u64,
        analysis: Analysis,
    ) -> Result<Self, LiveError> {
        let duration = Time::from_frames(frames, rate_hz).map_err(|_| LiveError::InvalidMedia)?;
        if frames == 0
            || duration.ticks() > MAX_MEDIA_SECONDS * TICKS_PER_SECOND
            || analysis.key.is_some_and(|key| key.root >= 12)
        {
            return Err(LiveError::InvalidMedia);
        }
        if analysis
            .beats
            .as_ref()
            .is_some_and(|beats| beats.duration() != duration)
        {
            return Err(LiveError::InvalidBeatMap);
        }
        Ok(Self {
            digest,
            kind,
            rate_hz,
            frames,
            duration,
            analysis,
        })
    }

    pub const fn digest(&self) -> MediaDigest {
        self.digest
    }

    pub const fn kind(&self) -> MediaKind {
        self.kind
    }

    /// The rate of the file itself.
    pub const fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    pub const fn frames(&self) -> u64 {
        self.frames
    }

    pub const fn duration(&self) -> Time {
        self.duration
    }

    pub const fn analysis(&self) -> &Analysis {
        &self.analysis
    }

    fn same_file(&self, other: &Self) -> bool {
        (self.digest, self.kind, self.rate_hz, self.frames)
            == (other.digest, other.kind, other.rate_hz, other.frames)
    }
}

/// One insert of a vocal rack.
#[derive(Debug, Clone, PartialEq)]
pub struct RackSlot {
    pub id: SlotId,
    pub plugin: PluginState,
}

impl RackSlot {
    /// A built-in insert at settings a live rack accepts.
    pub fn built_in(effect: BuiltInEffect) -> Result<Self, LiveError> {
        let mut plugin = effect.unit();
        // The only default that delays the signal.
        if effect == BuiltInEffect::Gate
            && let Some(look_ahead) = effect.parameter(GATE_LOOK_AHEAD)
        {
            plugin.set_setting(look_ahead, 0.);
        }
        let slot = Self {
            id: SlotId::new(),
            plugin,
        };
        slot.validate()?;
        Ok(slot)
    }

    pub fn is_external(&self) -> bool {
        self.plugin.key().built_in().is_none()
    }

    fn validate(&self) -> Result<(), LiveError> {
        let plugin = &self.plugin;
        plugin.validate().map_err(|_| LiveError::InvalidSlot)?;
        let allowed = plugin.sidechain().is_none()
            && match plugin.key() {
                PluginKey::BuiltIn(effect) => match effect {
                    BuiltInEffect::Equalizer => zero(plugin, EQ_PHASE),
                    BuiltInEffect::Gate => zero(plugin, GATE_LOOK_AHEAD),
                    BuiltInEffect::Compressor | BuiltInEffect::DeEsser => true,
                    BuiltInEffect::Limiter | BuiltInEffect::Reverb | BuiltInEffect::Delay => false,
                },
                PluginKey::AudioUnit { .. } | PluginKey::Clap { .. } | PluginKey::Vst3 { .. } => {
                    true
                }
            };
        if allowed {
            Ok(())
        } else {
            Err(LiveError::InvalidSlot)
        }
    }
}

fn setting(plugin: &PluginState, address: u64) -> Option<f32> {
    let parameter = plugin.key().built_in()?.parameter(address)?;
    plugin.setting(parameter)
}

fn zero(plugin: &PluginState, address: u64) -> bool {
    setting(plugin, address) == Some(0.)
}

/// The levels and switches one scene recalls.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub id: SceneId,
    pub name: Arc<str>,
    pub mic_db: f32,
    pub mic_muted: bool,
    pub backing_db: f32,
    pub backing_muted: bool,
    /// [`SEND_SILENCE_DB`] is off.
    pub reverb_send_db: f32,
    pub delay_send_db: f32,
    pub bypassed: BTreeSet<SlotId>,
    pub pitch: PitchSettings,
}

impl Scene {
    /// Unity levels, nothing muted or bypassed and the sends off.
    pub fn new(name: &str) -> Result<Self, LiveError> {
        Ok(Self {
            id: SceneId::new(),
            name: trimmed_name(name)?,
            mic_db: 0.,
            mic_muted: false,
            backing_db: 0.,
            backing_muted: false,
            reverb_send_db: SEND_SILENCE_DB,
            delay_send_db: SEND_SILENCE_DB,
            bypassed: BTreeSet::new(),
            pitch: PitchSettings::default(),
        })
    }

    fn validate(&self) -> Result<(), LiveError> {
        let send = |db: f32| db == SEND_SILENCE_DB || (MIN_GAIN_DB..=MAX_SEND_DB).contains(&db);
        check_name(&self.name)?;
        self.pitch.validate()?;
        if gain(self.mic_db)
            && gain(self.backing_db)
            && send(self.reverb_send_db)
            && send(self.delay_send_db)
        {
            Ok(())
        } else {
            Err(LiveError::InvalidScene)
        }
    }
}

/// A range never contains NaN or an infinity.
fn gain(db: f32) -> bool {
    (MIN_GAIN_DB..=MAX_GAIN_DB).contains(&db)
}

/// The vocal chain of one song: serial inserts, then parallel wet-only reverb and delay.
#[derive(Debug, Clone, PartialEq)]
pub struct SongPreset(Arc<SongData>);

#[derive(Debug, Clone, PartialEq)]
struct SongData {
    pitch: PitchEngine,
    inserts: Vec<RackSlot>,
    reverb: PluginState,
    delay: PluginState,
    initial_scene: SceneId,
    scenes: Vec<Scene>,
}

impl SongPreset {
    pub fn new(
        inserts: Vec<RackSlot>,
        reverb: PluginState,
        delay: PluginState,
        initial_scene: SceneId,
        scenes: Vec<Scene>,
    ) -> Result<Self, LiveError> {
        check_slots(&inserts)?;
        if inserts.len() > MAX_INSERTS
            || inserts.iter().filter(|slot| slot.is_external()).count() > MAX_EXTERNAL_INSERTS
            || scenes.len() > MAX_SCENES
        {
            return Err(LiveError::Limit);
        }
        for (effect, mix, plugin) in [
            (BuiltInEffect::Reverb, REVERB_MIX, &reverb),
            (BuiltInEffect::Delay, DELAY_MIX, &delay),
        ] {
            if plugin.validate().is_err()
                || plugin.sidechain().is_some()
                || plugin.key().built_in() != Some(effect)
                || setting(plugin, mix) != Some(100.)
            {
                return Err(LiveError::InvalidPreset);
            }
        }
        let slots: BTreeSet<SlotId> = inserts.iter().map(|slot| slot.id).collect();
        let mut ids = BTreeSet::new();
        for scene in &scenes {
            scene.validate()?;
            if !ids.insert(scene.id) {
                return Err(LiveError::DuplicateId);
            }
            if !scene.bypassed.is_subset(&slots) {
                return Err(LiveError::InvalidScene);
            }
        }
        // Also refuses an empty scene list.
        if !ids.contains(&initial_scene) {
            return Err(LiveError::InvalidScene);
        }
        Ok(Self(Arc::new(SongData {
            pitch: PitchEngine::None,
            inserts,
            reverb,
            delay,
            initial_scene,
            scenes,
        })))
    }

    pub fn inserts(&self) -> &[RackSlot] {
        &self.0.inserts
    }

    pub fn pitch(&self) -> &PitchEngine {
        &self.0.pitch
    }

    /// Restore an already consistent snapshot, never repair malformed saved scenes.
    pub fn with_pitch(mut self, pitch: PitchEngine) -> Result<Self, LiveError> {
        pitch.validate(self.inserts(), self.scenes())?;
        Arc::make_mut(&mut self.0).pitch = pitch;
        Ok(self)
    }

    /// Transfer ownership of the wet switch only when changing processors.
    pub fn switch_pitch(mut self, pitch: PitchEngine) -> Result<Self, LiveError> {
        let old = self.pitch().slot();
        let new = pitch.slot();
        if old != new
            || (matches!(self.pitch(), PitchEngine::None) && matches!(pitch, PitchEngine::BuiltIn))
        {
            for scene in &mut Arc::make_mut(&mut self.0).scenes {
                if let Some(slot) = old {
                    scene.bypassed.insert(slot);
                }
                scene.pitch.enabled = new.is_some_and(|slot| !scene.bypassed.remove(&slot));
            }
        }
        self.with_pitch(pitch)
    }

    pub fn reverb(&self) -> &PluginState {
        &self.0.reverb
    }

    pub fn delay(&self) -> &PluginState {
        &self.0.delay
    }

    pub fn initial_scene(&self) -> SceneId {
        self.0.initial_scene
    }

    pub fn scenes(&self) -> &[Scene] {
        &self.0.scenes
    }

    pub fn scene(&self, id: SceneId) -> Option<&Scene> {
        self.0.scenes.iter().find(|scene| scene.id == id)
    }

    /// The same preset without a slot, which also leaves every scene's bypass list.
    pub fn without_slot(&self, id: SlotId) -> Result<Self, LiveError> {
        let mut data = SongData::clone(&self.0);
        data.inserts.retain(|slot| slot.id != id);
        if data.inserts.len() == self.0.inserts.len() {
            return Err(LiveError::InvalidSlot);
        }
        if data.pitch.slot() == Some(id) {
            data.pitch = PitchEngine::None;
        }
        for scene in &mut data.scenes {
            scene.bypassed.remove(&id);
        }
        Ok(Self(Arc::new(data)))
    }
}

impl Default for SongPreset {
    fn default() -> Self {
        let scene = Scene::new(DEFAULT_SCENE_NAME).expect("a valid name");
        Self(Arc::new(SongData {
            pitch: PitchEngine::None,
            inserts: Vec::new(),
            reverb: BuiltInEffect::Reverb.unit(),
            delay: BuiltInEffect::Delay.unit(),
            initial_scene: scene.id,
            scenes: vec![scene],
        }))
    }
}

/// The set's one talk preset. It only holds built-in inserts, so it works without any plug-in host.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TalkPreset {
    inserts: Arc<[RackSlot]>,
    mic_db: f32,
}

impl TalkPreset {
    pub fn new(inserts: Vec<RackSlot>, mic_db: f32) -> Result<Self, LiveError> {
        check_slots(&inserts)?;
        let mut effects = BTreeSet::new();
        if !inserts.iter().all(|slot| {
            slot.plugin
                .key()
                .built_in()
                .is_some_and(|effect| effects.insert(effect))
        }) {
            return Err(LiveError::InvalidSlot);
        }
        if !gain(mic_db) {
            return Err(LiveError::InvalidPreset);
        }
        Ok(Self {
            inserts: inserts.into(),
            mic_db,
        })
    }

    pub fn inserts(&self) -> &[RackSlot] {
        &self.inserts
    }

    pub const fn mic_db(&self) -> f32 {
        self.mic_db
    }
}

fn check_slots(slots: &[RackSlot]) -> Result<(), LiveError> {
    let mut ids = BTreeSet::new();
    for slot in slots {
        slot.validate()?;
        if !ids.insert(slot.id) {
            return Err(LiveError::DuplicateId);
        }
    }
    Ok(())
}

/// What a vocal rack is prepared from.
#[derive(Debug, Clone, PartialEq)]
pub enum VocalPreset {
    Song(SongPreset),
    Talk(TalkPreset),
}

impl VocalPreset {
    pub fn inserts(&self) -> &[RackSlot] {
        match self {
            Self::Song(preset) => preset.inserts(),
            Self::Talk(preset) => preset.inserts(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveSong {
    id: SongId,
    name: Arc<str>,
    media: Arc<LiveMedia>,
    semitones: i8,
    loop_range: Option<Range<Time>>,
    preset: SongPreset,
}

impl LiveSong {
    /// A new song with the default preset.
    pub fn new(name: &str, media: LiveMedia) -> Result<Self, LiveError> {
        Ok(Self {
            id: SongId::new(),
            name: trimmed_name(name)?,
            media: Arc::new(media),
            semitones: 0,
            loop_range: None,
            preset: SongPreset::default(),
        })
    }

    /// A song read back with its identifier.
    pub fn restore(
        id: SongId,
        name: &str,
        media: Arc<LiveMedia>,
        semitones: i8,
        loop_range: Option<Range<Time>>,
        preset: SongPreset,
    ) -> Result<Self, LiveError> {
        Self {
            id,
            name: trimmed_name(name)?,
            media,
            semitones: 0,
            loop_range: None,
            preset,
        }
        .with_semitones(semitones)?
        .with_loop(loop_range)
    }

    pub fn with_name(mut self, name: &str) -> Result<Self, LiveError> {
        self.name = trimmed_name(name)?;
        Ok(self)
    }

    pub fn with_semitones(mut self, semitones: i8) -> Result<Self, LiveError> {
        if !(-MAX_TRANSPOSE..=MAX_TRANSPOSE).contains(&semitones) {
            return Err(LiveError::InvalidTranspose);
        }
        self.semitones = semitones;
        Ok(self)
    }

    pub fn with_loop(mut self, range: Option<Range<Time>>) -> Result<Self, LiveError> {
        if range.as_ref().is_some_and(|range| {
            range.end > self.media.duration()
                || range
                    .end
                    .ticks()
                    .checked_sub(range.start.ticks())
                    .is_none_or(|length| length < MIN_LOOP_TICKS)
        }) {
            return Err(LiveError::InvalidLoop);
        }
        self.loop_range = range;
        Ok(self)
    }

    pub fn with_preset(mut self, preset: SongPreset) -> Self {
        self.preset = preset;
        self
    }

    pub const fn id(&self) -> SongId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn media(&self) -> &Arc<LiveMedia> {
        &self.media
    }

    pub const fn semitones(&self) -> i8 {
        self.semitones
    }

    /// The A–B points. Whether repeating is on is never stored.
    pub fn loop_range(&self) -> Option<Range<Time>> {
        self.loop_range.clone()
    }

    pub const fn preset(&self) -> &SongPreset {
        &self.preset
    }

    pub fn vocal_preset(&self) -> VocalPreset {
        VocalPreset::Song(self.preset.clone())
    }
}

#[derive(Debug, Clone)]
pub enum LiveChange {
    Rename(String),
    /// Songs go to the end. A file already in the set keeps its analysis.
    Add(Vec<LiveSong>),
    SetAnalysis {
        media: MediaDigest,
        analysis: Analysis,
    },
    /// `None` moves to the end.
    Move {
        song: SongId,
        before: Option<SongId>,
    },
    Remove(SongId),
    /// The whole edited song. Its file cannot change and its analysis is ignored.
    ReplaceSong(LiveSong),
    /// Takes [`VocalPreset::Talk`] only.
    SetTalk(VocalPreset),
}

#[derive(Debug, Clone)]
pub struct LiveSet {
    id: Uuid,
    name: Arc<str>,
    talk: VocalPreset,
    songs: Vec<LiveSong>,
    revision: u64,
    read_only: bool,
}

impl LiveSet {
    pub fn new(name: &str) -> Result<Self, LiveError> {
        Self::restore(
            Uuid::new_v4(),
            name,
            VocalPreset::Talk(TalkPreset::default()),
            Vec::new(),
        )
    }

    /// A set read back with its identifier, at revision 0. Songs with one file must agree on it.
    pub fn restore(
        id: Uuid,
        name: &str,
        talk: VocalPreset,
        mut songs: Vec<LiveSong>,
    ) -> Result<Self, LiveError> {
        if !matches!(talk, VocalPreset::Talk(_)) {
            return Err(LiveError::InvalidPreset);
        }
        if songs.len() > MAX_SONGS {
            return Err(LiveError::Limit);
        }
        let mut ids = BTreeSet::new();
        for index in 0..songs.len() {
            let (earlier, rest) = songs.split_at_mut(index);
            let song = &mut rest[0];
            if !ids.insert(song.id) {
                return Err(LiveError::DuplicateId);
            }
            if let Some(first) = earlier
                .iter()
                .find(|other| other.media.digest() == song.media.digest())
            {
                if first.media != song.media {
                    return Err(LiveError::InvalidMedia);
                }
                song.media = Arc::clone(&first.media);
            }
        }
        Ok(Self {
            id,
            name: trimmed_name(name)?,
            talk,
            songs,
            revision: 0,
            read_only: false,
        })
    }

    pub const fn id(&self) -> Uuid {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Always [`VocalPreset::Talk`].
    pub const fn talk(&self) -> &VocalPreset {
        &self.talk
    }

    /// In performance order.
    pub fn songs(&self) -> &[LiveSong] {
        &self.songs
    }

    pub fn song(&self, id: SongId) -> Option<&LiveSong> {
        self.songs.iter().find(|song| song.id == id)
    }

    /// Every file the songs use, once each, in the order they first appear.
    pub fn media(&self) -> impl Iterator<Item = &Arc<LiveMedia>> {
        let mut seen = BTreeSet::new();
        self.songs
            .iter()
            .map(|song| &song.media)
            .filter(move |media| seen.insert(media.digest()))
    }

    /// Goes up with every change. Compare with the saved one to tell whether the set is dirty.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// For a set whose file another writer holds. Only storage knows that.
    pub(in crate::session) fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// Applies the whole change or none of it. A change to what is already there does nothing.
    pub fn execute(&mut self, change: LiveChange) -> Result<(), LiveError> {
        if self.read_only {
            return Err(LiveError::ReadOnly);
        }
        let revision = self.revision.checked_add(1).ok_or(LiveError::Limit)?;
        match change {
            LiveChange::Rename(name) => {
                let name = trimmed_name(&name)?;
                if name == self.name {
                    return Ok(());
                }
                self.name = name;
            }
            LiveChange::Add(songs) => {
                if songs.is_empty() {
                    return Ok(());
                }
                let mut next = self.songs.clone();
                next.extend(songs);
                if next.len() > MAX_SONGS {
                    return Err(LiveError::Limit);
                }
                let mut ids: BTreeSet<SongId> = self.songs.iter().map(|song| song.id).collect();
                for index in self.songs.len()..next.len() {
                    let (earlier, rest) = next.split_at_mut(index);
                    let song = &mut rest[0];
                    if !ids.insert(song.id) {
                        return Err(LiveError::DuplicateId);
                    }
                    if let Some(first) = earlier
                        .iter()
                        .find(|other| other.media.digest() == song.media.digest())
                    {
                        adopt_media(song, &first.media)?;
                    }
                }
                self.songs = next;
            }
            LiveChange::SetAnalysis { media, analysis } => {
                let current = self
                    .songs
                    .iter()
                    .find(|song| song.media.digest() == media)
                    .map(|song| &song.media)
                    .ok_or(LiveError::UnknownMedia)?;
                if current.analysis == analysis {
                    return Ok(());
                }
                let next = Arc::new(LiveMedia::new(
                    media,
                    current.kind,
                    current.rate_hz,
                    current.frames,
                    analysis,
                )?);
                for song in &mut self.songs {
                    if song.media.digest() == media {
                        song.media = Arc::clone(&next);
                    }
                }
            }
            LiveChange::Move { song, before } => {
                let from = self.position(song)?;
                let to = match before {
                    Some(before) => self.position(before)?,
                    None => self.songs.len(),
                };
                if to == from || to == from + 1 {
                    return Ok(());
                }
                if from < to {
                    self.songs[from..to].rotate_left(1);
                } else {
                    self.songs[to..=from].rotate_right(1);
                }
            }
            LiveChange::Remove(song) => {
                let index = self.position(song)?;
                self.songs.remove(index);
            }
            LiveChange::ReplaceSong(mut song) => {
                let index = self.position(song.id)?;
                adopt_media(&mut song, &self.songs[index].media)?;
                if song == self.songs[index] {
                    return Ok(());
                }
                self.songs[index] = song;
            }
            LiveChange::SetTalk(talk) => {
                if !matches!(talk, VocalPreset::Talk(_)) {
                    return Err(LiveError::InvalidPreset);
                }
                if talk == self.talk {
                    return Ok(());
                }
                self.talk = talk;
            }
        }
        self.revision = revision;
        Ok(())
    }

    fn position(&self, id: SongId) -> Result<usize, LiveError> {
        self.songs
            .iter()
            .position(|song| song.id == id)
            .ok_or(LiveError::UnknownSong)
    }
}

/// Gives `song` the set's copy of its file, which must be the same one.
fn adopt_media(song: &mut LiveSong, media: &Arc<LiveMedia>) -> Result<(), LiveError> {
    if !media.same_file(&song.media) {
        return Err(LiveError::InvalidMedia);
    }
    song.media = Arc::clone(media);
    Ok(())
}

fn check_name(name: &str) -> Result<(), LiveError> {
    if versions::valid_name(name) && name.chars().count() <= MAX_NAME_CHARS {
        Ok(())
    } else {
        Err(LiveError::InvalidName)
    }
}

fn trimmed_name(name: &str) -> Result<Arc<str>, LiveError> {
    let name = name.trim();
    check_name(name)?;
    Ok(name.into())
}
