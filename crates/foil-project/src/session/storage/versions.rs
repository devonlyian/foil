use std::{fmt, marker::PhantomData};

use serde::de::{Error as _, MapAccess, Visitor};
use uuid::{Uuid, Version};

use super::*;
use crate::session::versions::{
    Branch, BranchId, Checkpoint, CheckpointId, MAIN_BRANCH, VersionReason, Working, valid_name,
};

type Key = String;
const INVALID: StorageError = StorageError::Invalid("invalid version history");
const REFERENCE_LIMIT: StorageError =
    StorageError::Invalid("version history expands beyond the supported size");
// A small file may share an enormous object among many different songs. Bound
// the cost of materializing distinct arrangements, not the number of branches.
const MAX_EXPANDED_BYTES: u64 = 4 * MAX_PROJECT_BYTES;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchEntry<S> {
    id: BranchId,
    name: String,
    base: Option<CheckpointId>,
    head: Option<CheckpointId>,
    #[serde(
        deserialize_with = "required_option",
        bound(deserialize = "S: Deserialize<'de>")
    )]
    working: Option<S>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointEntry<S> {
    id: CheckpointId,
    branch: BranchId,
    parent: Option<CheckpointId>,
    song: S,
    label: String,
    reason: VersionReason,
    author: String,
    created_at_ms: u64,
    request_id: Option<Uuid>,
}

fn required_option<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(value)
}

#[derive(Debug)]
pub(super) struct CapturedVersions {
    project_id: Uuid,
    active_branch: BranchId,
    next_branch_id: u64,
    next_checkpoint_id: u64,
    high_water: Counters,
    branches: Vec<BranchEntry<SongSnapshot>>,
    checkpoints: Vec<CheckpointEntry<SongSnapshot>>,
    references: Vec<Reference>,
    tempo_view: Option<(u16, u16)>,
}

impl CapturedVersions {
    pub(super) fn new(
        book: &VersionBook,
        working: &SongSnapshot,
        tempo_view: Option<(u16, u16)>,
    ) -> Self {
        Self {
            project_id: book.project_id,
            active_branch: book.active,
            next_branch_id: book.next_branch,
            next_checkpoint_id: book.next_checkpoint,
            high_water: book.high_water.max(working.0.counters),
            branches: book
                .branches()
                .map(|branch| BranchEntry {
                    id: branch.id,
                    name: branch.name().to_owned(),
                    base: branch.base,
                    head: branch.head,
                    working: branch.working().cloned(),
                })
                .collect(),
            checkpoints: book
                .checkpoints()
                .map(|checkpoint| CheckpointEntry {
                    id: checkpoint.id,
                    branch: checkpoint.branch,
                    parent: checkpoint.parent,
                    song: checkpoint.song.clone(),
                    label: checkpoint.label().to_owned(),
                    reason: checkpoint.reason,
                    author: checkpoint.author().to_owned(),
                    created_at_ms: checkpoint.created_at_ms,
                    request_id: checkpoint.request_id,
                })
                .collect(),
            references: book.references.clone(),
            tempo_view,
        }
    }

    fn songs(&self) -> impl Iterator<Item = &SongSnapshot> {
        self.branches
            .iter()
            .filter_map(|branch| branch.working.as_ref())
            .chain(self.checkpoints.iter().map(|checkpoint| &checkpoint.song))
    }

    pub(super) fn validate_paths(&self, working: &SongSnapshot) -> Result<(), StorageError> {
        for media in std::iter::once(working)
            .chain(self.songs())
            .flat_map(SongSnapshot::media_in_use)
        {
            let path = media.fingerprint().path();
            if path.to_str().is_none() {
                return Err(StorageError::PathEncoding(path.to_owned()));
            }
        }
        Ok(())
    }

    pub(super) fn media_layout(
        &self,
        working: &SongSnapshot,
    ) -> (Vec<MediaEntry>, BTreeMap<Key, MediaEntry>) {
        // Map indices count per song, so each entry matches the one `encode` writes.
        let capture = |media: &MediaSource, maps: &mut SourceMaps| {
            MediaEntry::capture(media, maps).expect("capture validated media paths")
        };
        let mut maps = SourceMaps::default();
        let root = working
            .media_in_use()
            .map(|media| capture(media, &mut maps))
            .collect();
        let mut objects = BTreeMap::new();
        for song in self.songs() {
            let mut maps = SourceMaps::default();
            for media in song.media_in_use() {
                let entry = Object::Media(capture(media, &mut maps));
                let (key, _) = digest(&entry).expect("serialize a media entry");
                if let Object::Media(entry) = entry {
                    objects.entry(key).or_insert(entry);
                }
            }
        }
        (root, objects)
    }

    pub(super) fn encode(&self, working: &SongSnapshot) -> Result<ProjectWire, StorageError> {
        let mut root = working.wire()?;
        root.next_track_id = self.high_water.next_track_id;
        root.next_clip_id = self.high_water.next_clip_id;
        root.next_media_id = self.high_water.next_media_id;
        root.next_take_id = Some(self.high_water.next_take_id);
        root.next_event_id = Some(self.high_water.next_event_id);
        root.references = (!self.references.is_empty())
            .then(|| {
                self.references
                    .iter()
                    .map(ReferenceEntry::capture)
                    .collect::<Result<_, _>>()
            })
            .transpose()?;
        root.tempo_view = self.tempo_view.map(TempoViewEntry::capture);
        let mut encoder = Encoder::default();
        let branches = self
            .branches
            .iter()
            .map(|branch| {
                Ok(BranchEntry {
                    id: branch.id,
                    name: branch.name.clone(),
                    base: branch.base,
                    head: branch.head,
                    working: branch
                        .working
                        .as_ref()
                        .map(|song| encoder.song(song))
                        .transpose()?,
                })
            })
            .collect::<Result<_, StorageError>>()?;
        let checkpoints = self
            .checkpoints
            .iter()
            .map(|checkpoint| {
                Ok(CheckpointEntry {
                    id: checkpoint.id,
                    branch: checkpoint.branch,
                    parent: checkpoint.parent,
                    song: encoder.song(&checkpoint.song)?,
                    label: checkpoint.label.clone(),
                    reason: checkpoint.reason,
                    author: checkpoint.author.clone(),
                    created_at_ms: checkpoint.created_at_ms,
                    request_id: checkpoint.request_id,
                })
            })
            .collect::<Result<_, StorageError>>()?;
        root.versions = Some(VersionWire {
            project_id: self.project_id,
            active_branch: self.active_branch,
            next_branch_id: self.next_branch_id,
            next_checkpoint_id: self.next_checkpoint_id,
            high_water: self.high_water,
            branches,
            checkpoints,
            songs: encoder.songs,
            objects: encoder.objects,
            merged: working.0.merged.to_vec(),
        });
        Ok(root)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VersionWire {
    project_id: Uuid,
    active_branch: BranchId,
    next_branch_id: u64,
    next_checkpoint_id: u64,
    high_water: Counters,
    branches: Vec<BranchEntry<Key>>,
    checkpoints: Vec<CheckpointEntry<Key>>,
    #[serde(deserialize_with = "unique_map")]
    songs: BTreeMap<Key, SongEntry>,
    #[serde(deserialize_with = "unique_map")]
    objects: BTreeMap<Key, Object>,
    /// What the active working copy has merged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    merged: Vec<CheckpointId>,
}

// serde's standard map deserializer otherwise accepts duplicate JSON keys.
fn unique_map<'de, D: Deserializer<'de>, V: Deserialize<'de>>(
    deserializer: D,
) -> Result<BTreeMap<Key, V>, D::Error> {
    struct Unique<V>(PhantomData<V>);
    impl<'de, V: Deserialize<'de>> Visitor<'de> for Unique<V> {
        type Value = BTreeMap<Key, V>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a version table with unique keys")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
            let mut values = BTreeMap::new();
            while let Some((key, value)) = access.next_entry()? {
                if values.insert(key, value).is_some() {
                    return Err(A::Error::custom("duplicate version table key"));
                }
            }
            Ok(values)
        }
    }
    deserializer.deserialize_map(Unique(PhantomData))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SongEntry {
    tempo_bpm: u16,
    counters: Counters,
    master: MasterEntry,
    tracks: Vec<Key>,
    clips: Vec<Key>,
    midi_clips: Vec<Key>,
    takes: Vec<Key>,
    midi_takes: Vec<Key>,
    crossfades: Vec<Key>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    approvals: Vec<Key>,
    media: Vec<Key>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    fx: Option<Key>,
    // Left out when empty, so that the digests of older songs stay valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    merged: Vec<CheckpointId>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    timing: Option<TimingEntry>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    source_maps: Option<Vec<MapEntry>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    stretch_new_tracks: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "record",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Object {
    Track(TrackEntry),
    Clip(ClipEntry),
    MidiClip(MidiClipEntry),
    Take(TakeEntry),
    MidiTake(MidiTakeEntry),
    Crossfade(CrossfadeEntry),
    Approval(super::super::proposal::ApprovalRecord),
    Media(MediaEntry),
    Fx(FxWire),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Track,
    Clip,
    MidiClip,
    Take,
    MidiTake,
    Crossfade,
    Approval,
    Media,
    Fx,
}

impl Object {
    fn kind(&self) -> Kind {
        match self {
            Self::Track(_) => Kind::Track,
            Self::Clip(_) => Kind::Clip,
            Self::MidiClip(_) => Kind::MidiClip,
            Self::Take(_) => Kind::Take,
            Self::MidiTake(_) => Kind::MidiTake,
            Self::Crossfade(_) => Kind::Crossfade,
            Self::Approval(_) => Kind::Approval,
            Self::Media(_) => Kind::Media,
            Self::Fx(_) => Kind::Fx,
        }
    }
    fn media(&self) -> Option<&MediaEntry> {
        if let Self::Media(media) = self {
            Some(media)
        } else {
            None
        }
    }
}

impl SongEntry {
    fn lists(&self) -> [(Kind, &[Key]); 9] {
        [
            (Kind::Track, &self.tracks),
            (Kind::Clip, &self.clips),
            (Kind::MidiClip, &self.midi_clips),
            (Kind::Take, &self.takes),
            (Kind::MidiTake, &self.midi_takes),
            (Kind::Crossfade, &self.crossfades),
            (Kind::Approval, &self.approvals),
            (Kind::Media, &self.media),
            (Kind::Fx, self.fx.as_slice()),
        ]
    }

    fn expand(&self, objects: &BTreeMap<Key, Object>) -> ProjectWire {
        // validate() checked these lookups and kinds once, before expansion.
        macro_rules! entries {
            ($list:ident, $variant:ident) => {
                self.$list
                    .iter()
                    .map(|key| match &objects[key] {
                        Object::$variant(entry) => entry.clone(),
                        _ => unreachable!("validated object kind"),
                    })
                    .collect()
            };
        }
        ProjectWire {
            format: FORMAT.into(),
            format_version: FORMAT_VERSION,
            saved_with: String::new(),
            ticks_per_second: TICKS_PER_SECOND,
            tempo_bpm: self.tempo_bpm,
            next_track_id: self.counters.next_track_id,
            next_clip_id: self.counters.next_clip_id,
            next_media_id: self.counters.next_media_id,
            next_take_id: Some(self.counters.next_take_id),
            next_event_id: Some(self.counters.next_event_id),
            media: entries!(media, Media),
            tracks: entries!(tracks, Track),
            master: self.master.clone(),
            clips: entries!(clips, Clip),
            takes: Some(entries!(takes, Take)),
            midi_clips: Some(entries!(midi_clips, MidiClip)),
            midi_takes: Some(entries!(midi_takes, MidiTake)),
            crossfades: Some(entries!(crossfades, Crossfade)),
            approvals: Some(entries!(approvals, Approval)),
            fx: self.fx.as_ref().map(|key| {
                let Object::Fx(fx) = &objects[key] else {
                    unreachable!("validated FX object kind");
                };
                fx.clone()
            }),
            references: None,
            versions: None,
            timing: self.timing.clone(),
            tempo_view: None,
            source_maps: self.source_maps.clone(),
            stretch_new_tracks: self.stretch_new_tracks,
        }
    }
}

#[derive(Default)]
struct Encoder {
    by_snapshot: HashMap<*const super::super::versions::Song, Key>,
    songs: BTreeMap<Key, SongEntry>,
    objects: BTreeMap<Key, Object>,
    encoded_bytes: u64,
}

impl Encoder {
    fn song(&mut self, snapshot: &SongSnapshot) -> Result<Key, StorageError> {
        let identity = Arc::as_ptr(&snapshot.0);
        if let Some(key) = self.by_snapshot.get(&identity) {
            return Ok(key.clone());
        }
        let song = snapshot.wire()?;
        let entry = SongEntry {
            tempo_bpm: song.tempo_bpm,
            counters: snapshot.0.counters,
            master: song.master,
            tracks: self.intern(song.tracks, Object::Track)?,
            clips: self.intern(song.clips, Object::Clip)?,
            midi_clips: self.intern(song.midi_clips.unwrap_or_default(), Object::MidiClip)?,
            takes: self.intern(song.takes.unwrap_or_default(), Object::Take)?,
            midi_takes: self.intern(song.midi_takes.unwrap_or_default(), Object::MidiTake)?,
            crossfades: self.intern(song.crossfades.unwrap_or_default(), Object::Crossfade)?,
            approvals: self.intern(song.approvals.unwrap_or_default(), Object::Approval)?,
            media: self.intern(song.media, Object::Media)?,
            fx: song
                .fx
                .map(|fx| self.intern_one(Object::Fx(fx)))
                .transpose()?,
            merged: snapshot.0.merged.to_vec(),
            timing: song.timing,
            source_maps: song.source_maps,
            stretch_new_tracks: song.stretch_new_tracks,
        };
        let (key, bytes) = digest(&entry)?;
        if let std::collections::btree_map::Entry::Vacant(slot) = self.songs.entry(key.clone()) {
            add_size(&mut self.encoded_bytes, bytes + 64, MAX_PROJECT_BYTES)?;
            slot.insert(entry);
        }
        self.by_snapshot.insert(identity, key.clone());
        Ok(key)
    }

    fn intern<T>(
        &mut self,
        entries: Vec<T>,
        object: impl Fn(T) -> Object,
    ) -> Result<Vec<Key>, StorageError> {
        entries
            .into_iter()
            .map(|entry| self.intern_one(object(entry)))
            .collect()
    }

    fn intern_one(&mut self, object: Object) -> Result<Key, StorageError> {
        let (key, bytes) = digest(&object)?;
        match self.objects.entry(key.clone()) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                add_size(&mut self.encoded_bytes, bytes + 64, MAX_PROJECT_BYTES)?;
                slot.insert(object);
            }
            std::collections::btree_map::Entry::Occupied(mut slot) => {
                merge_fingerprints(slot.get_mut(), object);
            }
        }
        Ok(key)
    }
}

fn merge_fingerprints(existing: &mut Object, duplicate: Object) {
    if let (Object::Media(existing), Object::Media(duplicate)) = (existing, duplicate) {
        for source in duplicate.fingerprints {
            if !existing.fingerprints.contains(&source) {
                existing.fingerprints.push(source);
            }
        }
    }
}

#[derive(Default)]
struct DigestWriter {
    hash: Sha256,
    bytes: u64,
}

impl Write for DigestWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.hash.update(data);
        self.bytes += data.len() as u64;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn digest(value: &impl Serialize) -> Result<(Key, u64), StorageError> {
    let mut output = DigestWriter::default();
    serde_json::to_writer(&mut output, value)?;
    Ok((digest_hex(output.hash.finalize().into()), output.bytes))
}

fn add_size(total: &mut u64, additional: u64, limit: u64) -> Result<(), StorageError> {
    *total = total
        .checked_add(additional)
        .filter(|&size| size <= limit)
        .ok_or(REFERENCE_LIMIT)?;
    Ok(())
}

impl VersionWire {
    pub(super) fn initial(high_water: Counters) -> Self {
        let active_branch = BranchId(1);
        Self {
            project_id: Uuid::new_v4(),
            active_branch,
            next_branch_id: 2,
            next_checkpoint_id: 1,
            high_water,
            branches: vec![BranchEntry {
                id: active_branch,
                name: MAIN_BRANCH.into(),
                base: None,
                head: None,
                working: None,
            }],
            checkpoints: Vec::new(),
            songs: BTreeMap::new(),
            objects: BTreeMap::new(),
            merged: Vec::new(),
        }
    }

    pub(super) fn validate(&self) -> Result<(), StorageError> {
        if self.project_id.get_version() != Some(Version::Random)
            || self.branches.is_empty()
            || self.branches[0].id.get() != 1
            || self.branches[0].name != MAIN_BRANCH
            || self.branches[0].base.is_some()
            || self.next_checkpoint_id == 0
        {
            return Err(INVALID);
        }
        let branches: HashMap<_, _> = self
            .branches
            .iter()
            .map(|branch| (branch.id, branch))
            .collect();
        let checkpoints: HashMap<_, _> = self
            .checkpoints
            .iter()
            .map(|checkpoint| (checkpoint.id, checkpoint))
            .collect();
        if self
            .branches
            .windows(2)
            .any(|rows| rows[0].id >= rows[1].id)
            || self
                .checkpoints
                .windows(2)
                .any(|rows| rows[0].id >= rows[1].id)
            || !branches.contains_key(&self.active_branch)
        {
            return Err(INVALID);
        }
        let mut names = HashSet::new();
        let mut used_songs = HashSet::new();
        for branch in &self.branches {
            if branch.id.get() == 0
                || branch.id.get() >= self.next_branch_id
                || !valid_name(&branch.name)
                || !names.insert(branch.name.as_str())
                || (branch.id == self.active_branch) != branch.working.is_none()
                || (branch.id.get() != 1 && branch.base.is_none())
                || branch.base.is_some_and(|base| {
                    checkpoints
                        .get(&base)
                        .is_none_or(|point| point.branch >= branch.id)
                })
                || branch.head.is_some_and(|head| {
                    checkpoints.get(&head).is_none_or(|point| {
                        Some(head) != branch.base
                            && (point.branch != branch.id || !point.reason.moves_head())
                    })
                })
                || (branch.base.is_some() && branch.head.is_none())
            {
                return Err(INVALID);
            }
            if let Some(song) = &branch.working {
                used_songs.insert(song);
            }
        }
        let mut heads = HashMap::new();
        for checkpoint in &self.checkpoints {
            let branch = branches.get(&checkpoint.branch).ok_or(INVALID)?;
            let expected = heads.entry(checkpoint.branch).or_insert(branch.base);
            if checkpoint.id.get() == 0 || checkpoint.id.get() >= self.next_checkpoint_id
                || !valid_name(&checkpoint.label) || !valid_name(&checkpoint.author)
                // Each checkpoint refers to the user head at creation, not the previous safety copy.
                || checkpoint.parent != *expected
                || branch.base.is_some_and(|base| base >= checkpoint.id)
            {
                return Err(INVALID);
            }
            if checkpoint.reason.moves_head() {
                *expected = Some(checkpoint.id);
            }
            used_songs.insert(&checkpoint.song);
        }
        if self
            .branches
            .iter()
            .any(|branch| heads.get(&branch.id).copied().unwrap_or(branch.base) != branch.head)
        {
            return Err(INVALID);
        }
        if used_songs.len() != self.songs.len()
            || used_songs.iter().any(|key| !self.songs.contains_key(*key))
        {
            return Err(INVALID);
        }
        let valid_merges = |merged: &[CheckpointId]| {
            let mut branches = HashSet::new();
            merged.is_sorted_by(|a, b| a < b)
                && merged.iter().all(|id| {
                    checkpoints
                        .get(id)
                        .is_some_and(|point| branches.insert(point.branch))
                })
        };
        if !valid_merges(&self.merged)
            || !self.songs.values().all(|song| valid_merges(&song.merged))
            || self.checkpoints.iter().any(|checkpoint| {
                // Sorted, so the last one is the newest.
                self.songs[&checkpoint.song].merged.last() >= Some(&checkpoint.id)
            })
        {
            return Err(INVALID);
        }
        let mut bytes_by_object = HashMap::new();
        for (key, object) in &self.objects {
            if matches!(object, Object::Fx(fx) if fx.is_empty()) {
                return Err(INVALID);
            }
            let (actual, bytes) = digest(object)?;
            if *key != actual {
                return Err(INVALID);
            }
            bytes_by_object.insert(key, bytes);
        }
        let mut expanded_bytes = 0;
        let mut used_objects = HashSet::new();
        for (key, song) in &self.songs {
            if *key != digest(song)?.0 || self.high_water.max(song.counters) != self.high_water {
                return Err(INVALID);
            }
            let mut unique = HashSet::new();
            for (kind, keys) in song.lists() {
                for key in keys {
                    if !unique.insert(key)
                        || self
                            .objects
                            .get(key)
                            .is_none_or(|object| object.kind() != kind)
                    {
                        return Err(INVALID);
                    }
                    used_objects.insert(key);
                    add_size(
                        &mut expanded_bytes,
                        bytes_by_object[key],
                        MAX_EXPANDED_BYTES,
                    )?;
                }
            }
        }
        if used_objects.len() != self.objects.len() {
            return Err(INVALID);
        }
        Ok(())
    }

    pub(super) fn media_count(&self) -> usize {
        self.media_entries().count()
    }

    pub(super) fn media_entries(&self) -> impl Iterator<Item = &MediaEntry> {
        self.objects.values().filter_map(Object::media)
    }

    pub(super) fn has_timing(&self) -> bool {
        self.songs.values().any(|song| song.timing.is_some())
    }

    pub(super) fn has_audio_timing(&self) -> bool {
        self.songs
            .values()
            .any(|song| song.source_maps.is_some() || song.stretch_new_tracks.is_some())
            || self.objects.values().any(|object| match object {
                Object::Track(track) => track.tempo_mode.is_some(),
                Object::Media(media) => media.file_timing.is_some(),
                Object::Clip(clip) => clip.placement.is_some(),
                Object::Take(take) => take.placement.is_some(),
                _ => false,
            })
    }

    pub(super) fn has_layers(&self) -> bool {
        self.objects.values().any(|object| match object {
            Object::Track(track) => track.play_overlaps.is_some(),
            Object::Clip(clip) => clip.layer.is_some(),
            _ => false,
        })
    }

    pub(super) fn has_fx(&self) -> bool {
        self.songs.values().any(|song| song.fx.is_some())
            || self
                .objects
                .values()
                .any(|object| object.kind() == Kind::Fx)
    }

    pub(super) fn has_track_automation(&self) -> bool {
        self.objects
            .values()
            .any(|object| matches!(object, Object::Track(track) if track.has_automation()))
    }

    pub(super) fn has_merges(&self) -> bool {
        !self.merged.is_empty()
            || self.songs.values().any(|song| !song.merged.is_empty())
            || self.checkpoints.iter().any(|checkpoint| {
                matches!(
                    checkpoint.reason,
                    VersionReason::BeforeMerge | VersionReason::MergeSource | VersionReason::Merge
                )
            })
    }

    pub(super) fn has_au_instruments(&self) -> bool {
        self.objects
            .values()
            .any(|object| matches!(object, Object::Track(track) if track.has_au_instrument()))
    }

    pub(super) fn has_clap(&self) -> bool {
        self.objects.values().any(|object| match object {
            Object::Track(track) => track.has_clap(),
            Object::Fx(fx) => fx.has_clap(),
            _ => false,
        })
    }

    pub(super) fn has_vst3(&self) -> bool {
        self.objects.values().any(|object| match object {
            Object::Track(track) => track.has_vst3(),
            Object::Fx(fx) => fx.has_vst3(),
            _ => false,
        })
    }

    pub(super) fn has_built_in(&self) -> bool {
        self.objects.values().any(|object| match object {
            Object::Track(track) => track.has_built_in(),
            Object::Fx(fx) => fx.has_built_in(),
            _ => false,
        })
    }

    pub(super) fn has_plugin_automation(&self) -> bool {
        self.objects.values().any(|object| match object {
            Object::Track(track) => track.has_plugin_automation(),
            Object::Fx(fx) => fx.has_own_values(),
            _ => false,
        })
    }

    pub(super) fn has_buses_or_sidechains(&self) -> bool {
        self.objects.values().any(|object| match object {
            Object::Track(track) => track.output.is_some(),
            Object::Fx(fx) => fx.has_buses_or_sidechains(),
            _ => false,
        })
    }

    pub(super) fn has_mastering(&self) -> bool {
        self.objects
            .values()
            .any(|object| matches!(object, Object::Fx(fx) if fx.has_mastering()))
    }

    pub(super) fn has_rendered_audio(&self) -> bool {
        self.objects.values().any(|object| match object {
            Object::Track(track) => track.frozen.is_some(),
            Object::Media(media) => media.rendered,
            _ => false,
        })
    }

    pub(super) fn has_muted_parts(&self) -> bool {
        self.objects.values().any(|object| match object {
            Object::MidiClip(clip) => clip.muted,
            Object::MidiTake(take) => take.has_muted_parts(),
            _ => false,
        })
    }

    pub(super) fn has_mix_approvals(&self) -> bool {
        self.objects
            .values()
            .any(|object| matches!(object, Object::Approval(record) if record.has_mix()))
    }

    pub(super) fn has_recordings(&self) -> bool {
        self.objects.values().any(
            |object| matches!(object, Object::Take(entry) if entry.kind == TakeKindEntry::Recorded),
        )
    }

    pub(super) fn recorded_keys(&self) -> HashSet<&Key> {
        let mut recorded = HashSet::new();
        for song in self.songs.values() {
            let recorded_ids: HashSet<_> = song
                .takes
                .iter()
                .filter_map(|key| {
                    if let Some(Object::Take(entry)) = self.objects.get(key)
                        && entry.kind == TakeKindEntry::Recorded
                    {
                        Some(entry.media)
                    } else {
                        None
                    }
                })
                .collect();
            recorded.extend(song.media.iter().filter(|key| {
                self.objects
                    .get(*key)
                    .and_then(Object::media)
                    .is_some_and(|entry| recorded_ids.contains(&entry.id))
            }));
        }
        recorded
    }

    pub(super) fn recorded_media(&self) -> impl Iterator<Item = &MediaEntry> {
        self.recorded_keys()
            .into_iter()
            .filter_map(|key| self.objects.get(key).and_then(Object::media))
    }

    pub(super) fn apply_media(
        &mut self,
        mut apply: impl FnMut(&mut MediaEntry) -> Result<(), StorageError>,
    ) -> Result<(), StorageError> {
        for object in self.objects.values_mut() {
            if let Object::Media(entry) = object {
                apply(entry)?;
            }
        }
        Ok(())
    }

    pub(super) fn set_relative_paths(
        &mut self,
        project_dir: Option<&Path>,
    ) -> Result<(), StorageError> {
        let mut keys = HashMap::new();
        let objects = std::mem::take(&mut self.objects);
        for (old, mut object) in objects {
            let new = if let Object::Media(entry) = &mut object {
                entry.set_relative(project_dir);
                digest(&object)?.0
            } else {
                old.clone()
            };
            if old != new {
                keys.insert(old, new.clone());
            }
            match self.objects.entry(new) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(object);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    merge_fingerprints(slot.get_mut(), object)
                }
            }
        }
        if keys.is_empty() {
            return Ok(());
        }
        let mut songs = HashMap::new();
        for (old, mut song) in std::mem::take(&mut self.songs) {
            let mut changed = false;
            for key in &mut song.media {
                if let Some(new) = keys.get(key) {
                    key.clone_from(new);
                    changed = true;
                }
            }
            let new = if changed {
                digest(&song)?.0
            } else {
                old.clone()
            };
            if old != new {
                songs.insert(old, new.clone());
            }
            self.songs.entry(new).or_insert(song);
        }
        for branch in &mut self.branches {
            if let Some(key) = &mut branch.working
                && let Some(new) = songs.get(key)
            {
                key.clone_from(new);
            }
        }
        for checkpoint in &mut self.checkpoints {
            if let Some(new) = songs.get(&checkpoint.song) {
                checkpoint.song.clone_from(new);
            }
        }
        Ok(())
    }

    pub(super) fn install(
        self,
        session: &mut Session,
        project_dir: Option<&Path>,
        sources: Vec<Option<SourceInfo>>,
    ) -> Result<(), StorageError> {
        self.validate()?;
        if self.high_water.max(Counters::read(session)) != self.high_water {
            return Err(INVALID);
        }
        let resolved: HashMap<_, _> = self
            .objects
            .iter()
            .filter(|(_, object)| object.kind() == Kind::Media)
            .map(|(key, _)| key)
            .zip(sources)
            .collect();
        let mut loaded = HashMap::new();
        for (key, song) in &self.songs {
            let sources = song.media.iter().map(|key| resolved[key].clone()).collect();
            let mut wire = song.expand(&self.objects);
            wire.upgrade()?;
            let mut arrangement = wire.into_session(project_dir, sources)?;
            arrangement.merged = song.merged.as_slice().into();
            loaded.insert(key, arrangement.song_snapshot());
        }
        let book = &mut session.versions;
        book.project_id = self.project_id;
        book.active = self.active_branch;
        book.next_branch = self.next_branch_id;
        book.next_checkpoint = self.next_checkpoint_id;
        book.high_water = self.high_water;
        book.branches = self
            .branches
            .into_iter()
            .map(|branch| Branch {
                id: branch.id,
                name: branch.name.into(),
                base: branch.base,
                head: branch.head,
                working: branch.working.map(|key| Working {
                    song: loaded[&key].clone(),
                    history: History::default(),
                }),
            })
            .collect();
        book.checkpoints = self
            .checkpoints
            .into_iter()
            .map(|checkpoint| Checkpoint {
                id: checkpoint.id,
                branch: checkpoint.branch,
                parent: checkpoint.parent,
                song: loaded[&checkpoint.song].clone(),
                label: checkpoint.label.into(),
                reason: checkpoint.reason,
                author: checkpoint.author.into(),
                created_at_ms: checkpoint.created_at_ms,
                request_id: checkpoint.request_id,
            })
            .collect();
        book.mark_loaded();
        self.high_water.install(session);
        session.merged = self.merged.into();
        Ok(())
    }
}
