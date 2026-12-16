use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    path::Component,
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::*;
use crate::time::SUPPORTED_SAMPLE_RATES_HZ;

pub const EXTENSION: &str = "foil";
pub const RECOVERY_EXTENSION: &str = "foil-recovery";
pub const MEDIA_DIR: &str = "media";
const FORMAT: &str = "foil-project";
const FORMAT_VERSION: u32 = 2;
const MAX_PROJECT_BYTES: u64 = 64 * 1024 * 1024;
const COPY_BUFFER_BYTES: usize = 1024 * 1024;
const RECORDINGS_DIR: &str = "recordings";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFile {
    format: String,
    format_version: u32,
    saved_with: String,
    ticks_per_second: u64,
    tempo_bpm: u16,
    next_track_id: u64,
    next_clip_id: u64,
    next_media_id: u64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    next_take_id: Option<u64>,
    media: Vec<MediaEntry>,
    tracks: Vec<TrackEntry>,
    master: MasterEntry,
    clips: Vec<ClipEntry>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    takes: Option<Vec<TakeEntry>>,
}

// Version 1 did not have these keys. An explicitly present null is not an absent key.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaEntry {
    id: u64,
    relative_path: Option<String>,
    absolute_path: String,
    // A live snapshot can reject sources changed since they were loaded. This is not saved.
    #[serde(skip)]
    recording_modified: Option<SystemTime>,
    byte_len: u64,
    sample_rate_hz: u32,
    channels: u16,
    frames: u64,
    sample_format: SampleFormatEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum SampleFormatEntry {
    PcmU8,
    PcmI16,
    PcmI24,
    PcmI32,
    Float32,
}

impl From<PcmFormat> for SampleFormatEntry {
    fn from(value: PcmFormat) -> Self {
        match value {
            PcmFormat::U8 => Self::PcmU8,
            PcmFormat::I16 => Self::PcmI16,
            PcmFormat::I24 => Self::PcmI24,
            PcmFormat::I32 => Self::PcmI32,
            PcmFormat::F32 => Self::Float32,
        }
    }
}

impl From<SampleFormatEntry> for PcmFormat {
    fn from(value: SampleFormatEntry) -> Self {
        match value {
            SampleFormatEntry::PcmU8 => Self::U8,
            SampleFormatEntry::PcmI16 => Self::I16,
            SampleFormatEntry::PcmI24 => Self::I24,
            SampleFormatEntry::PcmI32 => Self::I32,
            SampleFormatEntry::Float32 => Self::F32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackEntry {
    id: u64,
    name: String,
    gain_db: f32,
    pan: f32,
    muted: bool,
    solo: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MasterEntry {
    gain_db: f32,
    pan: f32,
    muted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClipEntry {
    id: u64,
    track: u64,
    media: u64,
    name: String,
    start_ticks: u64,
    end_ticks: u64,
    source_start_ticks: u64,
    gain_db: f32,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    take_id: Option<Option<u64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TakeEntry {
    id: u64,
    track: u64,
    media: u64,
    start_ticks: u64,
    end_ticks: u64,
    source_start_ticks: u64,
    gain_db: f32,
    kind: TakeKindEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TakeKindEntry {
    Recorded,
    Original,
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("This is not a Foil project file")]
    NotProject,
    #[error("This project needs a newer version of Foil (project format {0})")]
    NewerFormat(u32),
    #[error("The project file is damaged: {0}")]
    Invalid(&'static str),
    #[error("The project file is damaged: {0}")]
    Syntax(#[from] serde_json::Error),
    #[error("{} has a name that is not valid Unicode. Rename the file and import it again", .0.display())]
    PathEncoding(PathBuf),
    #[error("The demo cannot be saved")]
    Demo,
    #[error("“{0}” already exists and is not a Foil project folder")]
    Occupied(String),
    #[error("Collecting media was canceled")]
    Canceled,
    #[error("Use a recording-aware save to verify this project's audio takes")]
    RecordingsRequireVerification,
    #[error("Recording {} changed or does not match the project. Locate the original WAV and try again", .0.display())]
    RecordingChanged(PathBuf),
    #[error("A different file already exists at {}. Choose another project folder or rename the conflicting file", .0.display())]
    RecordingConflict(PathBuf),
}

pub enum SaveTarget {
    Existing(PathBuf),
    New(PathBuf),
}

impl Session {
    pub fn to_project_file(&self) -> Result<ProjectFile, StorageError> {
        if self.is_demo() {
            return Err(StorageError::Demo);
        }
        let value = |param| self.value(param).expect("stored mixer parameter");
        let recordings: HashSet<_> = self
            .takes
            .iter()
            .filter(|take| take.kind() == TakeKind::Recorded)
            .map(Take::media)
            .collect();
        let media = self
            .media_in_use()
            .map(|media| {
                let source = media.fingerprint();
                let path = source.path();
                Ok(MediaEntry {
                    id: media.id().get(),
                    relative_path: None,
                    absolute_path: path
                        .to_str()
                        .ok_or_else(|| StorageError::PathEncoding(path.to_owned()))?
                        .to_owned(),
                    recording_modified: (!media.is_offline() && recordings.contains(&media.id()))
                        .then(|| source.modified()),
                    byte_len: source.byte_len(),
                    sample_rate_hz: source.rate_hz(),
                    channels: source.channels(),
                    frames: source.total_frames(),
                    sample_format: source.format().into(),
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let tracks = self
            .channels()
            .iter()
            .filter_map(|channel| {
                let ChannelId::Audio(id) = channel.id() else {
                    return None;
                };
                Some(TrackEntry {
                    id,
                    name: channel.name().to_owned(),
                    gain_db: value(Param::Gain(channel.id())),
                    pan: value(Param::Pan(channel.id())),
                    muted: self.muted(channel.id()),
                    solo: self.solo(channel.id()),
                })
            })
            .collect();
        let clips = self
            .clips()
            .iter()
            .map(|clip| {
                let (
                    ClipId::Audio(id),
                    ChannelId::Audio(track),
                    Material::Wav(media),
                    ClipSpan::Wav {
                        time, source_start, ..
                    },
                ) = (clip.id(), clip.channel(), clip.material(), &clip.span)
                else {
                    unreachable!("non-demo clips contain WAV audio")
                };
                ClipEntry {
                    id,
                    track,
                    media: media.get(),
                    name: clip.name().to_owned(),
                    start_ticks: time.start.ticks(),
                    end_ticks: time.end.ticks(),
                    source_start_ticks: source_start.ticks(),
                    gain_db: value(Param::ClipGain(clip.id())),
                    take_id: Some(clip.take_id().map(TakeId::get)),
                }
            })
            .collect();
        let takes = self
            .takes
            .iter()
            .map(|take| {
                let ChannelId::Audio(track) = take.track() else {
                    unreachable!("takes belong to audio tracks");
                };
                let time = take.time_range();
                TakeEntry {
                    id: take.id().get(),
                    track,
                    media: take.media().get(),
                    start_ticks: time.start.ticks(),
                    end_ticks: time.end.ticks(),
                    source_start_ticks: take.source_start().ticks(),
                    gain_db: take.gain_db(),
                    kind: match take.kind() {
                        TakeKind::Recorded => TakeKindEntry::Recorded,
                        TakeKind::Original => TakeKindEntry::Original,
                    },
                }
            })
            .collect();
        Ok(ProjectFile {
            format: FORMAT.into(),
            format_version: FORMAT_VERSION,
            saved_with: env!("CARGO_PKG_VERSION").into(),
            ticks_per_second: TICKS_PER_SECOND,
            tempo_bpm: self.tempo().bpm(),
            next_track_id: self.next_channel,
            next_clip_id: self.next_clip,
            next_media_id: self.next_media,
            next_take_id: Some(self.next_take),
            media,
            tracks,
            master: MasterEntry {
                gain_db: value(Param::Gain(ChannelId::Master)),
                pan: value(Param::Pan(ChannelId::Master)),
                muted: self.muted(ChannelId::Master),
            },
            clips,
            takes: Some(takes),
        })
    }

    pub fn from_project_file(
        mut file: ProjectFile,
        project_dir: Option<&Path>,
        sources: Vec<Option<SourceInfo>>,
    ) -> Result<Session, StorageError> {
        file.upgrade()?;
        let missing = || StorageError::Invalid("version 2 is missing the take list or counter");
        let mut takes = file.takes.take().ok_or_else(missing)?;
        let next_take = file.next_take_id.ok_or_else(missing)?;
        if file.ticks_per_second != TICKS_PER_SECOND {
            return Err(StorageError::Invalid("unsupported time base"));
        }
        if file.tempo_bpm == 0 {
            return Err(StorageError::Invalid("tempo must be positive"));
        }
        if sources.len() != file.media.len() {
            return Err(StorageError::Invalid("media list does not match"));
        }
        if file.tracks.len() > MAX_SOURCE_TRACKS {
            return Err(StorageError::Invalid("too many tracks"));
        }
        file.clips.sort_unstable_by_key(|clip| clip.id);
        takes.sort_unstable_by_key(|take| take.id);
        let track_ids: HashSet<_> = file.tracks.iter().map(|track| track.id).collect();
        let media: HashMap<_, _> = file.media.iter().map(|entry| (entry.id, entry)).collect();
        if track_ids.len() != file.tracks.len()
            || media.len() != file.media.len()
            || file.clips.windows(2).any(|pair| pair[0].id == pair[1].id)
            || takes.windows(2).any(|pair| pair[0].id == pair[1].id)
        {
            return Err(StorageError::Invalid("duplicate ID"));
        }
        if track_ids.iter().any(|&id| id >= file.next_track_id)
            || file
                .clips
                .last()
                .is_some_and(|clip| clip.id >= file.next_clip_id)
            || media.keys().any(|&id| id >= file.next_media_id)
            || next_take == 0
            || takes.first().is_some_and(|take| take.id == 0)
            || takes.last().is_some_and(|take| take.id >= next_take)
        {
            return Err(StorageError::Invalid("ID counter is behind an existing ID"));
        }
        if file.media.iter().any(|entry| {
            !SUPPORTED_SAMPLE_RATES_HZ.contains(&entry.sample_rate_hz)
                || !matches!(entry.channels, 1 | 2)
                || entry.frames == 0
        }) {
            return Err(StorageError::Invalid("invalid media entry"));
        }
        file.validate_mix()?;
        if file
            .clips
            .iter()
            .any(|clip| !track_ids.contains(&clip.track) || !media.contains_key(&clip.media))
        {
            return Err(StorageError::Invalid(
                "clip refers to a missing track or media",
            ));
        }
        if file
            .clips
            .iter()
            .any(|clip| !clip.fits_source(media[&clip.media]))
        {
            return Err(StorageError::Invalid("clip exceeds its source"));
        }
        let mut recorded_media = HashSet::new();
        for take in &takes {
            let source = media
                .get(&take.media)
                .filter(|_| track_ids.contains(&take.track))
                .ok_or(StorageError::Invalid(
                    "take refers to a missing track or media",
                ))?;
            if take.kind == TakeKindEntry::Recorded {
                if source.sample_format != SampleFormatEntry::Float32 {
                    return Err(StorageError::Invalid("recorded take is not Float32"));
                }
                recorded_media.insert(take.media);
            }
            if !valid_param(Param::ClipGain(ClipId::Audio(0)), take.gain_db) {
                return Err(StorageError::Invalid("take gain out of range"));
            }
            if !fits_source(
                take.start_ticks,
                take.end_ticks,
                take.source_start_ticks,
                source,
            ) {
                return Err(StorageError::Invalid("take exceeds its source"));
            }
        }
        for clip in &file.clips {
            if let Some(id) = clip.take_id.flatten() {
                let take = takes
                    .binary_search_by_key(&id, |take| take.id)
                    .ok()
                    .map(|ix| &takes[ix])
                    .ok_or(StorageError::Invalid("clip refers to a missing take"))?;
                let clip_end = clip.source_start_ticks + (clip.end_ticks - clip.start_ticks);
                let take_end = take.source_start_ticks + (take.end_ticks - take.start_ticks);
                if clip.media != take.media
                    || clip.source_start_ticks < take.source_start_ticks
                    || clip_end > take_end
                {
                    return Err(StorageError::Invalid("clip does not fit its take"));
                }
            }
        }
        let mut by_time: Vec<_> = file.clips.iter().collect();
        by_time.sort_unstable_by_key(|clip| (clip.track, clip.start_ticks));
        if by_time
            .windows(2)
            .any(|pair| pair[0].track == pair[1].track && pair[0].end_ticks > pair[1].start_ticks)
        {
            return Err(StorageError::Invalid("clips overlap on a track"));
        }

        let mut session = Session::empty();
        session.tempo = TempoMap::with_bpm(file.tempo_bpm);
        session.next_channel = file.next_track_id;
        session.next_clip = file.next_clip_id;
        session.next_media = file.next_media_id;
        session.next_take = next_take;
        session.takes = takes
            .into_iter()
            .map(|take| Take {
                id: TakeId(take.id),
                track: ChannelId::Audio(take.track),
                media: MediaId(take.media),
                time: Time::from_ticks(take.start_ticks)..Time::from_ticks(take.end_ticks),
                source_start: Time::from_ticks(take.source_start_ticks),
                gain_db: take.gain_db,
                kind: match take.kind {
                    TakeKindEntry::Recorded => TakeKind::Recorded,
                    TakeKindEntry::Original => TakeKind::Original,
                },
            })
            .collect();
        session.channels.reserve(file.tracks.len());
        for (ix, track) in file.tracks.into_iter().enumerate() {
            let id = ChannelId::Audio(track.id);
            session
                .channels
                .insert(ix, Channel::plain(id, Arc::from(track.name)));
            session
                .mix
                .restore_channel(id, track.gain_db, track.pan, track.muted);
            if track.solo {
                session.mix.solo.insert(id);
            }
        }
        session.mix.restore_channel(
            ChannelId::Master,
            file.master.gain_db,
            file.master.pan,
            file.master.muted,
        );
        session.clips.reserve(file.clips.len());
        for clip in file.clips {
            let id = ClipId::Audio(clip.id);
            let start = Time::from_ticks(clip.start_ticks);
            let end = Time::from_ticks(clip.end_ticks);
            session.clips.push(Arc::new(Clip {
                id,
                channel: ChannelId::Audio(clip.track),
                name: Arc::from(clip.name),
                span: ClipSpan::Wav {
                    time: start..end,
                    source_start: Time::from_ticks(clip.source_start_ticks),
                    rate_hz: media[&clip.media].sample_rate_hz,
                    take: clip.take_id.flatten().map(TakeId),
                },
                material: Material::Wav(MediaId(clip.media)),
                volume: Vec::new(),
            }));
            session.end_time = session.end_time.max(end);
            session.mix.values.insert(Param::ClipGain(id), clip.gain_db);
        }
        session.media = file
            .media
            .into_iter()
            .zip(sources)
            .map(|(entry, source)| {
                let source = source.filter(|source| {
                    entry.matches_geometry(source)
                        && (!recorded_media.contains(&entry.id)
                            || source.format() == PcmFormat::F32)
                });
                let offline = source.is_none();
                MediaSource {
                    id: MediaId(entry.id),
                    fingerprint: Arc::new(
                        source.unwrap_or_else(|| entry.offline_source(project_dir)),
                    ),
                    offline,
                }
            })
            .collect();
        session.media.sort_unstable_by_key(MediaSource::id);
        session.saved = session.mix.clone();
        Ok(session)
    }
}

impl Mix {
    fn restore_channel(&mut self, id: ChannelId, gain_db: f32, pan: f32, muted: bool) {
        self.values.insert(Param::Gain(id), gain_db);
        self.values.insert(Param::Pan(id), pan);
        if muted {
            self.muted.insert(id);
        }
    }
}

impl ClipEntry {
    fn fits_source(&self, media: &MediaEntry) -> bool {
        fits_source(
            self.start_ticks,
            self.end_ticks,
            self.source_start_ticks,
            media,
        )
    }
}

fn fits_source(
    start_ticks: u64,
    end_ticks: u64,
    source_start_ticks: u64,
    media: &MediaEntry,
) -> bool {
    end_ticks
        .checked_sub(start_ticks)
        .filter(|&len| len > 0)
        .and_then(|len| source_start_ticks.checked_add(len))
        .is_some_and(|end| {
            Time::from_frames(media.frames, media.sample_rate_hz)
                .is_ok_and(|duration| end <= duration.ticks())
        })
}

fn valid_param(param: Param, value: f32) -> bool {
    let (min, max) = param.bounds();
    (min..=max).contains(&value) && (!param.integral() || value.fract() == 0.)
}

impl ProjectFile {
    fn recorded_media_ids(&self) -> impl Iterator<Item = u64> {
        self.takes
            .iter()
            .flatten()
            .filter(|take| take.kind == TakeKindEntry::Recorded)
            .map(|take| take.media)
    }

    fn upgrade(&mut self) -> Result<(), StorageError> {
        if self.format != FORMAT {
            return Err(StorageError::NotProject);
        }
        match self.format_version {
            1 => {
                if self.takes.is_some()
                    || self.next_take_id.is_some()
                    || self.clips.iter().any(|clip| clip.take_id.is_some())
                {
                    return Err(StorageError::Invalid("version 1 contains take data"));
                }
                self.format_version = FORMAT_VERSION;
                self.takes = Some(Vec::new());
                self.next_take_id = Some(1);
            }
            FORMAT_VERSION => {
                if self.takes.is_none() || self.next_take_id.is_none() {
                    return Err(StorageError::Invalid(
                        "version 2 is missing the take list or counter",
                    ));
                }
            }
            version if version > FORMAT_VERSION => return Err(StorageError::NewerFormat(version)),
            _ => return Err(StorageError::Invalid("unsupported format version")),
        }
        for clip in &mut self.clips {
            clip.take_id.get_or_insert(None);
        }
        Ok(())
    }

    pub fn resolve_media(
        &self,
        project_dir: Option<&Path>,
        mut probe: impl FnMut(&Path) -> Option<SourceInfo>,
    ) -> Vec<Option<SourceInfo>> {
        self.media
            .iter()
            .map(|entry| {
                let (relative, absolute) = entry.candidates(project_dir);
                relative
                    .as_deref()
                    .into_iter()
                    .chain(absolute)
                    .find_map(|path| {
                        probe(path).filter(|source| {
                            entry.matches_geometry(source)
                                && entry.byte_len == source.byte_len()
                                && entry.sample_format == source.format().into()
                        })
                    })
            })
            .collect()
    }

    fn set_relative_paths(&mut self, project_dir: Option<&Path>) {
        for entry in &mut self.media {
            entry.relative_path =
                project_dir.and_then(|dir| relative_to(dir, Path::new(&entry.absolute_path)));
        }
    }

    fn validate_mix(&self) -> Result<(), StorageError> {
        let master = ChannelId::Master;
        if valid_param(Param::Gain(master), self.master.gain_db)
            && valid_param(Param::Pan(master), self.master.pan)
            && self.tracks.iter().all(|track| {
                let id = ChannelId::Audio(track.id);
                valid_param(Param::Gain(id), track.gain_db)
                    && valid_param(Param::Pan(id), track.pan)
            })
            && self
                .clips
                .iter()
                .all(|clip| valid_param(Param::ClipGain(ClipId::Audio(clip.id)), clip.gain_db))
        {
            Ok(())
        } else {
            Err(StorageError::Invalid("mixer value out of range"))
        }
    }
}

impl MediaEntry {
    fn candidates(&self, project_dir: Option<&Path>) -> (Option<PathBuf>, Option<&Path>) {
        let relative = project_dir
            .zip(self.relative_path.as_deref())
            .and_then(|(dir, path)| resolve(dir, path));
        let absolute = Path::new(&self.absolute_path);
        let absolute =
            (absolute.is_absolute() && relative.as_deref() != Some(absolute)).then_some(absolute);
        (relative, absolute)
    }

    fn matches_geometry(&self, source: &SourceInfo) -> bool {
        self.sample_rate_hz == source.rate_hz()
            && self.channels == source.channels()
            && self.frames == source.total_frames()
    }

    fn offline_source(self, project_dir: Option<&Path>) -> SourceInfo {
        let (relative, _) = self.candidates(project_dir);
        SourceInfo::new(
            relative.unwrap_or_else(|| PathBuf::from(self.absolute_path)),
            self.byte_len,
            SystemTime::UNIX_EPOCH,
            self.sample_rate_hz,
            self.channels,
            self.frames,
            self.sample_format.into(),
        )
    }
}

pub fn read_project(path: &Path) -> Result<ProjectFile, StorageError> {
    #[derive(Deserialize)]
    struct Header {
        format: Option<String>,
        format_version: Option<u32>,
    }

    let file = File::open(path)?;
    let too_large = StorageError::Invalid("the file is too large");
    if file.metadata()?.len() > MAX_PROJECT_BYTES {
        return Err(too_large);
    }
    let mut bytes = Vec::new();
    file.take(MAX_PROJECT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROJECT_BYTES {
        return Err(too_large);
    }
    let header: Header = serde_json::from_slice(&bytes)?;
    if header.format.as_deref() != Some(FORMAT) {
        return Err(StorageError::NotProject);
    }
    match header.format_version {
        Some(1 | FORMAT_VERSION) => {
            let mut project: ProjectFile = serde_json::from_slice(&bytes)?;
            project.upgrade()?;
            Ok(project)
        }
        Some(version) if version > FORMAT_VERSION => Err(StorageError::NewerFormat(version)),
        _ => Err(StorageError::Invalid("unsupported format version")),
    }
}

pub fn save_project(file: ProjectFile, target: SaveTarget) -> Result<PathBuf, StorageError> {
    if file.recorded_media_ids().next().is_some() {
        return Err(StorageError::RecordingsRequireVerification);
    }
    let path = save_path(target)?;
    publish_project(file, &path)?;
    sync_directory(parent_dir(&path))?;
    Ok(path)
}

/// Verifies recorded media and makes any external recordings portable before publishing the project.
/// Returns new fingerprints only for recordings whose paths moved.
pub fn save_with_recordings(
    mut file: ProjectFile,
    target: SaveTarget,
    mut probe: impl FnMut(&Path) -> Result<SourceInfo, StorageError>,
) -> Result<(PathBuf, Vec<(MediaId, SourceInfo)>), StorageError> {
    let ids: HashSet<_> = file.recorded_media_ids().collect();
    let path = save_path(target)?;
    let dir = parent_dir(&path);
    let media_dir = dir.join(MEDIA_DIR);
    let mut copies = RecordingCopies::default();
    let mut relocated = Vec::new();
    let prepared = (|| {
        for entry in file
            .media
            .iter_mut()
            .filter(|entry| ids.contains(&entry.id))
        {
            let source = Path::new(&entry.absolute_path);
            let source = source.canonicalize().map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", source.display()))
            })?;
            let verified = if source.starts_with(&media_dir) {
                let verified = verified_recording(entry, &source, &mut probe)?;
                if entry
                    .recording_modified
                    .is_some_and(|modified| modified != verified.modified())
                {
                    return Err(StorageError::RecordingChanged(source));
                }
                verified
            } else {
                copies.copy(entry, &source, &media_dir, &mut probe)?
            };
            if verified.path() != Path::new(&entry.absolute_path) {
                entry.absolute_path = verified
                    .path()
                    .to_str()
                    .ok_or_else(|| StorageError::PathEncoding(verified.path().to_owned()))?
                    .to_owned();
                relocated.push((MediaId(entry.id), verified));
            }
        }
        if !copies.files.is_empty() {
            sync_directory(&media_dir.join(RECORDINGS_DIR))?;
            sync_directory(&media_dir)?;
            sync_directory(dir)?;
        }
        publish_project(file, &path)
    })();
    if let Err(error) = prepared {
        return Err(copies.rollback(error));
    }

    // After the rename, a sync failure must not remove files the published project references.
    sync_directory(dir)?;
    Ok((path, relocated))
}

fn save_path(target: SaveTarget) -> Result<PathBuf, StorageError> {
    let path = match target {
        SaveTarget::New(chosen) => {
            let name = if chosen
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(EXTENSION))
            {
                chosen.file_stem()
            } else {
                chosen.file_name()
            }
            .and_then(|name| name.to_str())
            .ok_or_else(|| StorageError::PathEncoding(chosen.clone()))?;
            let dir = chosen.with_file_name(name);
            let path = dir.join(format!("{name}.{EXTENSION}"));
            match fs::metadata(&dir) {
                Ok(metadata) => {
                    if !metadata.is_dir()
                        || (fs::read_dir(&dir)?.next().transpose()?.is_some() && !path.is_file())
                    {
                        return Err(StorageError::Occupied(name.to_owned()));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            path
        }
        SaveTarget::Existing(path) => path,
    };
    let name = path
        .file_name()
        .ok_or_else(|| StorageError::PathEncoding(path.clone()))?;
    let dir = parent_dir(&path);
    fs::create_dir_all(dir)?;
    Ok(fs::canonicalize(dir)?.join(name))
}

fn publish_project(mut file: ProjectFile, path: &Path) -> Result<(), StorageError> {
    file.set_relative_paths(Some(parent_dir(path)));
    write_atomic(path, &project_bytes(&file)?)
}

pub fn recovery_path(project_file: &Path) -> PathBuf {
    project_file.with_extension(RECOVERY_EXTENSION)
}

pub fn write_recovery(
    mut file: ProjectFile,
    path: &Path,
    project_dir: Option<&Path>,
) -> Result<(), StorageError> {
    fs::create_dir_all(parent_dir(path))?;
    file.set_relative_paths(project_dir);
    write_atomic(path, &project_bytes(&file)?)?;
    sync_directory(parent_dir(path))?;
    Ok(())
}

pub fn remove_recovery(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn project_bytes(file: &ProjectFile) -> Result<Vec<u8>, serde_json::Error> {
    let mut bytes = serde_json::to_vec_pretty(file)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let (temp, mut file) = create_stage(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| fs::rename(&temp, path))
        .map_err(|error| cleanup_error(&temp, error.into()))
}

fn create_stage(path: &Path) -> Result<(PathBuf, File), StorageError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| StorageError::PathEncoding(path.to_owned()))?;
    let mut temp_name = OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let temp = path.with_file_name(temp_name);
    let file = File::create_new(&temp)?;
    Ok((temp, file))
}

fn sync_directory(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

fn cleanup_error(path: &Path, error: StorageError) -> StorageError {
    match remove_recovery(path) {
        Ok(()) => error,
        Err(cleanup) => removal_error(path, error, cleanup),
    }
}

fn removal_error(path: &Path, error: StorageError, cleanup: io::Error) -> StorageError {
    let kind = match &error {
        StorageError::Io(error) => error.kind(),
        _ => io::ErrorKind::Other,
    };
    io::Error::new(
        kind,
        format!("{error}; could not remove {}: {cleanup}", path.display()),
    )
    .into()
}

fn relative_to(base: &Path, target: &Path) -> Option<String> {
    if !base.is_absolute() || !target.is_absolute() {
        return None;
    }
    let (mut base, mut target) = (base.components().peekable(), target.components().peekable());
    if base.next() != target.next() {
        return None;
    }
    while base.peek().is_some() && base.peek() == target.peek() {
        base.next();
        target.next();
    }
    let mut relative = String::new();
    for piece in base.map(|_| Component::ParentDir).chain(target) {
        if !relative.is_empty() {
            relative.push('/');
        }
        relative.push_str(piece.as_os_str().to_str()?);
    }
    Some(relative)
}

fn resolve(project_dir: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = project_dir.to_owned();
    for piece in relative.split('/') {
        if piece.is_empty() || piece.contains(['\\', ':', '\0']) {
            return None;
        }
        if piece == ".." {
            if !path.pop() {
                return None;
            }
        } else {
            path.push(piece);
        }
    }
    Some(path)
}

pub fn is_collected(project_dir: &Path, media: &Path) -> bool {
    media.starts_with(project_dir.join(MEDIA_DIR))
}

#[derive(Default)]
struct RecordingCopies {
    files: Vec<PathBuf>,
    directories: Vec<PathBuf>,
    buffer: Vec<u8>,
}

impl RecordingCopies {
    fn copy(
        &mut self,
        entry: &MediaEntry,
        source: &Path,
        media_dir: &Path,
        probe: &mut impl FnMut(&Path) -> Result<SourceInfo, StorageError>,
    ) -> Result<SourceInfo, StorageError> {
        static NOT_CANCELED: AtomicBool = AtomicBool::new(false);

        let mut input = File::open(source)?;
        let before = input.metadata()?;
        let modified = before.modified()?;
        if !before.is_file()
            || before.len() != entry.byte_len
            || entry
                .recording_modified
                .is_some_and(|stamp| stamp != modified)
        {
            return Err(StorageError::RecordingChanged(source.to_owned()));
        }
        let dir = media_dir.join(RECORDINGS_DIR);
        if self.buffer.is_empty() {
            self.create_directory(media_dir)?;
            self.create_directory(&dir)?;
            self.buffer.resize(COPY_BUFFER_BYTES, 0);
        }
        let (stage, mut output) = create_stage(&dir.join("recording.wav"))?;
        let copied = hash_copy(&mut input, &mut output, &mut self.buffer, &NOT_CANCELED).and_then(
            |(len, digest)| {
                if len != before.len() {
                    return Err(StorageError::RecordingChanged(source.to_owned()));
                }
                output.sync_all()?;
                Ok(digest)
            },
        );
        drop(output);
        let result = copied.and_then(|digest| {
            let destination = dir.join(recording_name(digest));
            let reused = match fs::hard_link(&stage, &destination) {
                Ok(()) => {
                    self.files.push(destination.clone());
                    false
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => true,
                Err(_) => match File::create_new(&destination) {
                    Ok(mut output) => {
                        // Some filesystems do not support hard links.
                        self.files.push(destination.clone());
                        io::copy(&mut File::open(&stage)?, &mut output)?;
                        output.sync_all()?;
                        false
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => true,
                    Err(error) => return Err(error.into()),
                },
            };
            if reused
                && !hash_matches(
                    &destination,
                    before.len(),
                    digest,
                    &mut self.buffer,
                    &NOT_CANCELED,
                )?
            {
                return Err(StorageError::RecordingConflict(destination));
            }
            let verified = verified_recording(entry, &destination, probe)?;
            for after in [input.metadata()?, source.metadata()?] {
                if after.len() != before.len() || after.modified()? != modified {
                    return Err(StorageError::RecordingChanged(source.to_owned()));
                }
            }
            Ok(verified)
        });
        match result {
            Ok(verified) => {
                fs::remove_file(&stage)?;
                Ok(verified)
            }
            Err(error) => Err(cleanup_error(&stage, error)),
        }
    }

    fn create_directory(&mut self, path: &Path) -> Result<(), StorageError> {
        match fs::create_dir(path) {
            Ok(()) => self.directories.push(path.to_owned()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if path.canonicalize()? != path || !path.is_dir() {
                    return Err(StorageError::RecordingConflict(path.to_owned()));
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn rollback(self, mut error: StorageError) -> StorageError {
        for path in self.files {
            error = cleanup_error(&path, error);
        }
        for path in self.directories.into_iter().rev() {
            match fs::remove_dir(&path) {
                Ok(()) => {}
                Err(cleanup)
                    if matches!(
                        cleanup.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(cleanup) => error = removal_error(&path, error, cleanup),
            }
        }
        error
    }
}

fn recording_name(digest: [u8; 32]) -> String {
    use std::fmt::Write as _;

    let mut name = String::with_capacity(68);
    for byte in digest {
        write!(name, "{byte:02x}").expect("writing to String");
    }
    name.push_str(".wav");
    name
}

fn verified_recording(
    entry: &MediaEntry,
    path: &Path,
    probe: &mut impl FnMut(&Path) -> Result<SourceInfo, StorageError>,
) -> Result<SourceInfo, StorageError> {
    let verified = probe(path)?;
    if verified.path() != path
        || verified.byte_len() != entry.byte_len
        || !entry.matches_geometry(&verified)
        || verified.format() != PcmFormat::F32
    {
        return Err(StorageError::RecordingChanged(path.to_owned()));
    }
    Ok(verified)
}

pub fn collect_media(
    source: &Path,
    media_dir: &Path,
    canceled: &AtomicBool,
) -> Result<PathBuf, StorageError> {
    fs::create_dir_all(media_dir)?;
    let mut input = File::open(source)?;
    let temp = media_dir.join(format!(".collect-{}.tmp", std::process::id()));
    let mut output = File::create_new(&temp)?;
    let mut buffer = vec![0; COPY_BUFFER_BYTES];
    let copied = hash_copy(&mut input, &mut output, &mut buffer, canceled).and_then(|result| {
        output.sync_all()?;
        Ok(result)
    });
    drop(output);
    let result = copied.and_then(|(length, digest)| {
        let stem = source
            .file_stem()
            .ok_or_else(|| StorageError::PathEncoding(source.to_owned()))?;
        let stem = collected_name_part(stem);
        let ext = source
            .extension()
            .map_or(Cow::Borrowed("wav"), collected_name_part);
        let prefix = u64::from_be_bytes(digest[..8].try_into().expect("eight hash bytes"));
        let hex = format!("{prefix:016x}");
        for suffix in [&hex[..8], hex.as_str()] {
            check_canceled(canceled)?;
            let destination = media_dir.join(format!("{stem}-{suffix}.{ext}"));
            match fs::symlink_metadata(&destination) {
                Ok(_) => {
                    if hash_matches(&destination, length, digest, &mut buffer, canceled)? {
                        check_canceled(canceled)?;
                        fs::remove_file(&temp)?;
                        return Ok(destination);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    fs::rename(&temp, &destination)?;
                    return Ok(destination);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(StorageError::Invalid(
            "a different file already uses this media name",
        ))
    });
    result.map_err(|error| cleanup_error(&temp, error))
}

fn collected_name_part(part: &OsStr) -> Cow<'_, str> {
    let part = part.to_string_lossy();
    let reserved = ['/', '\\', ':', '\0'];
    if part.contains(reserved) {
        Cow::Owned(part.replace(reserved, "_"))
    } else {
        part
    }
}

fn check_canceled(canceled: &AtomicBool) -> Result<(), StorageError> {
    if canceled.load(Ordering::Relaxed) {
        Err(StorageError::Canceled)
    } else {
        Ok(())
    }
}

fn hash_matches(
    path: &Path,
    length: u64,
    digest: [u8; 32],
    buffer: &mut [u8],
    canceled: &AtomicBool,
) -> Result<bool, StorageError> {
    let before = path.symlink_metadata()?;
    if !before.is_file() || before.len() != length {
        return Ok(false);
    }
    let mut input = File::open(path)?;
    let actual = hash_copy(&mut input, &mut io::sink(), buffer, canceled)?;
    let after = path.symlink_metadata()?;
    Ok(actual == (length, digest)
        && after.is_file()
        && after.len() == length
        && after.modified()? == before.modified()?)
}

fn hash_copy(
    input: &mut File,
    output: &mut impl Write,
    buffer: &mut [u8],
    canceled: &AtomicBool,
) -> Result<(u64, [u8; 32]), StorageError> {
    let mut hash = Sha256::new();
    let mut len = 0;
    loop {
        check_canceled(canceled)?;
        let count = input.read(buffer)?;
        if count == 0 {
            return Ok((len, hash.finalize().into()));
        }
        let chunk = &buffer[..count];
        output.write_all(chunk)?;
        hash.update(chunk);
        len += count as u64;
    }
}

#[cfg(test)]
mod tests;
