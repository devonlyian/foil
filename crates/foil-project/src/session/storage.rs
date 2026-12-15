use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    path::Component,
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::*;
use crate::time::SUPPORTED_SAMPLE_RATES_HZ;

pub const EXTENSION: &str = "foil";
pub const RECOVERY_EXTENSION: &str = "foil-recovery";
pub const MEDIA_DIR: &str = "media";
const FORMAT: &str = "foil-project";
const FORMAT_VERSION: u32 = 1;
const MAX_PROJECT_BYTES: u64 = 64 * 1024 * 1024;
const COPY_BUFFER_BYTES: usize = 1024 * 1024;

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
    media: Vec<MediaEntry>,
    tracks: Vec<TrackEntry>,
    master: MasterEntry,
    clips: Vec<ClipEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaEntry {
    id: u64,
    relative_path: Option<String>,
    absolute_path: String,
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
        let media = self
            .media_sources()
            .iter()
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
            media,
            tracks,
            master: MasterEntry {
                gain_db: value(Param::Gain(ChannelId::Master)),
                pan: value(Param::Pan(ChannelId::Master)),
                muted: self.muted(ChannelId::Master),
            },
            clips,
        })
    }

    pub fn from_project_file(
        mut file: ProjectFile,
        project_dir: Option<&Path>,
        sources: Vec<Option<SourceInfo>>,
    ) -> Result<Session, StorageError> {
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
        let track_ids: HashSet<_> = file.tracks.iter().map(|track| track.id).collect();
        let media: HashMap<_, _> = file.media.iter().map(|entry| (entry.id, entry)).collect();
        if track_ids.len() != file.tracks.len()
            || media.len() != file.media.len()
            || file.clips.windows(2).any(|pair| pair[0].id == pair[1].id)
        {
            return Err(StorageError::Invalid("duplicate ID"));
        }
        if track_ids.iter().any(|&id| id >= file.next_track_id)
            || file
                .clips
                .last()
                .is_some_and(|clip| clip.id >= file.next_clip_id)
            || media.keys().any(|&id| id >= file.next_media_id)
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
                let source = source.filter(|source| entry.matches_geometry(source));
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
        let Some(length) = self
            .end_ticks
            .checked_sub(self.start_ticks)
            .filter(|&len| len > 0)
        else {
            return false;
        };
        self.source_start_ticks
            .checked_add(length)
            .is_some_and(|end| {
                Time::from_frames(media.frames, media.sample_rate_hz)
                    .is_ok_and(|duration| end <= duration.ticks())
            })
    }
}

impl ProjectFile {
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
        fn valid(param: Param, value: f32) -> bool {
            let (min, max) = param.bounds();
            (min..=max).contains(&value) && (!param.integral() || value.fract() == 0.)
        }
        let master = ChannelId::Master;
        if valid(Param::Gain(master), self.master.gain_db)
            && valid(Param::Pan(master), self.master.pan)
            && self.tracks.iter().all(|track| {
                let id = ChannelId::Audio(track.id);
                valid(Param::Gain(id), track.gain_db) && valid(Param::Pan(id), track.pan)
            })
            && self
                .clips
                .iter()
                .all(|clip| valid(Param::ClipGain(ClipId::Audio(clip.id)), clip.gain_db))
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
        Some(FORMAT_VERSION) => Ok(serde_json::from_slice(&bytes)?),
        Some(version) if version > FORMAT_VERSION => Err(StorageError::NewerFormat(version)),
        _ => Err(StorageError::Invalid("unsupported format version")),
    }
}

pub fn save_project(mut file: ProjectFile, target: SaveTarget) -> Result<PathBuf, StorageError> {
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
    let dir = fs::canonicalize(dir)?;
    let path = dir.join(name);
    file.set_relative_paths(Some(&dir));
    write_atomic(&path, &project_bytes(&file)?)?;
    Ok(path)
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
    write_atomic(path, &project_bytes(&file)?)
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
    let mut file = File::create_new(&temp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| fs::rename(&temp, path))
        .map_err(|error| cleanup_error(&temp, error.into()))?;
    #[cfg(unix)]
    File::open(parent_dir(path))?.sync_all()?;
    Ok(())
}

fn cleanup_error(path: &Path, error: StorageError) -> StorageError {
    match remove_recovery(path) {
        Ok(()) => error,
        Err(cleanup) => {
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
    }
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
            match fs::metadata(&destination) {
                Ok(metadata) => {
                    if metadata.is_file() && metadata.len() == length {
                        let (existing_len, existing_digest) = hash_copy(
                            &mut File::open(&destination)?,
                            &mut io::sink(),
                            &mut buffer,
                            canceled,
                        )?;
                        if existing_len == length && existing_digest == digest {
                            check_canceled(canceled)?;
                            fs::remove_file(&temp)?;
                            return Ok(destination);
                        }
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
