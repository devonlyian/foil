//! The `.foil-live` manifest, format version 2.
//!
//! Version 1 has no pitch fields: it reads as no engine and every scene's default settings.
//! Every value read is checked here or by the model before a [`LiveSet`] exists.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use super::LiveStorageError::{self, Invalid};
use crate::session::{
    effects::BuiltInEffect,
    live::{
        Analysis, BeatMap, KeyMode, LiveMedia, LiveSet, LiveSong, MAX_SONGS, MediaDigest,
        MediaKind, Meter, PitchBinding, PitchControl, PitchEngine, PitchSettings, RackSlot, Scene,
        SceneId, SlotId, SongId, SongKey, SongPreset, TalkPreset, VocalPreset,
    },
    routing::{AuKey, PluginKey, PluginState, Vst3Class},
    storage::{MAX_PROJECT_BYTES, fx::EncodedState},
};
use crate::time::Time;

const FORMAT: &str = "foil-live";
const FORMAT_VERSION: u32 = 2;
/// The last format without pitch correction.
const UNTUNED_VERSION: u32 = 1;

/// Read first, so that a newer format is refused before its fields are.
#[derive(Deserialize)]
struct Header {
    format: String,
    format_version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    format_version: u32,
    id: Uuid,
    name: String,
    talk: TalkEntry,
    media: Vec<MediaEntry>,
    songs: Vec<SongEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TalkEntry {
    inserts: Vec<SlotEntry>,
    mic_db: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaEntry {
    sha256: String,
    kind: KindEntry,
    rate_hz: u32,
    frames: u64,
    analysis: AnalysisEntry,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum KindEntry {
    Wav,
    Mp3,
    Flac,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalysisEntry {
    key: Option<KeyEntry>,
    beats: Option<BeatsEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyEntry {
    root: u8,
    mode: ModeEntry,
    estimated: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ModeEntry {
    Major,
    Minor,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BeatsEntry {
    meter: (u8, u8),
    first_downbeat: usize,
    downbeat_certain: bool,
    ticks: Vec<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SongEntry {
    id: Uuid,
    name: String,
    media_sha256: String,
    semitones: i8,
    loop_ticks: Option<(u64, u64)>,
    preset: PresetEntry,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetEntry {
    inserts: Vec<SlotEntry>,
    /// Every parameter of the reverb, by address.
    reverb: Vec<(u64, f64)>,
    delay: Vec<(u64, f64)>,
    initial_scene: Uuid,
    scenes: Vec<SceneEntry>,
    /// Absent in version 1 and required from version 2.
    #[serde(default, deserialize_with = "present")]
    pitch_engine: Option<EngineEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SceneEntry {
    id: Uuid,
    name: String,
    mic_db: f32,
    mic_muted: bool,
    backing_db: f32,
    backing_muted: bool,
    reverb_send_db: f32,
    delay_send_db: f32,
    bypassed: Vec<Uuid>,
    /// Absent in version 1 and required from version 2.
    #[serde(default, deserialize_with = "present")]
    pitch: Option<PitchSettings>,
}

/// The variants without data are empty so that stray fields on them are refused.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum EngineEntry {
    None {},
    BuiltIn {},
    External {
        slot: Uuid,
        bindings: Vec<BindingEntry>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingEntry {
    control: PitchControl,
    address: u64,
    minimum: f64,
    maximum: f64,
    /// `null` for a continuous parameter, but never left out.
    #[serde(deserialize_with = "Option::deserialize")]
    step: Option<f64>,
    values: Vec<Option<f64>>,
}

/// Reads a field that may be absent but not `null`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SlotEntry {
    BuiltIn {
        id: Uuid,
        identity: String,
        name: String,
        state_base64: EncodedState,
        own_values: Vec<(u64, f64)>,
    },
    Clap {
        id: Uuid,
        identity: String,
        version: String,
        name: String,
        state_base64: EncodedState,
        own_values: Vec<(u64, f64)>,
    },
    Vst3 {
        id: Uuid,
        identity: String,
        version: String,
        name: String,
        state_base64: EncodedState,
        own_values: Vec<(u64, f64)>,
    },
    Au {
        id: Uuid,
        identity: (u32, u32, u32),
        version: u32,
        name: String,
        state_base64: EncodedState,
        own_values: Vec<(u64, f64)>,
    },
}

pub(super) fn encode(set: &LiveSet) -> Result<Vec<u8>, LiveStorageError> {
    let VocalPreset::Talk(talk) = set.talk() else {
        return Err(Invalid);
    };
    // Refuse oversized plug-in state before making its text copies.
    let state_bytes = talk
        .inserts()
        .iter()
        .chain(set.songs().iter().flat_map(|song| song.preset().inserts()))
        .fold(0_u64, |total, slot| {
            total.saturating_add(slot.plugin.state().len() as u64)
        });
    if state_bytes > MAX_PROJECT_BYTES / 4 * 3 {
        return Err(Invalid);
    }
    let manifest = Manifest {
        format: FORMAT.to_owned(),
        format_version: FORMAT_VERSION,
        id: set.id(),
        name: set.name().to_owned(),
        talk: TalkEntry {
            inserts: talk.inserts().iter().map(slot_entry).collect(),
            mic_db: talk.mic_db(),
        },
        media: set.media().map(|media| media_entry(media)).collect(),
        songs: set.songs().iter().map(song_entry).collect(),
    };
    let bytes = serde_json::to_vec(&manifest)?;
    if bytes.len() as u64 > MAX_PROJECT_BYTES {
        return Err(Invalid);
    }
    Ok(bytes)
}

pub(super) fn decode(bytes: &[u8]) -> Result<LiveSet, LiveStorageError> {
    if bytes.len() as u64 > MAX_PROJECT_BYTES {
        return Err(Invalid);
    }
    let header: Header = serde_json::from_slice(bytes)?;
    if header.format != FORMAT || !matches!(header.format_version, UNTUNED_VERSION | FORMAT_VERSION)
    {
        return Err(Invalid);
    }
    let manifest: Manifest = serde_json::from_slice(bytes)?;
    if manifest.songs.len() > MAX_SONGS || manifest.media.len() > manifest.songs.len() {
        return Err(Invalid);
    }

    let mut media = BTreeMap::new();
    for entry in manifest.media {
        let entry = read_media(entry)?;
        if media.insert(entry.digest(), Arc::new(entry)).is_some() {
            return Err(Invalid);
        }
    }
    let tuned = header.format_version == FORMAT_VERSION;
    let mut used = BTreeSet::new();
    let songs = manifest
        .songs
        .into_iter()
        .map(|song| {
            let digest: MediaDigest = song.media_sha256.parse()?;
            let file = media.get(&digest).ok_or(Invalid)?;
            used.insert(digest);
            Ok(LiveSong::restore(
                SongId(song.id),
                &song.name,
                Arc::clone(file),
                song.semitones,
                song.loop_ticks
                    .map(|(start, end)| Time::from_ticks(start)..Time::from_ticks(end)),
                read_preset(song.preset, tuned)?,
            )?)
        })
        .collect::<Result<Vec<_>, LiveStorageError>>()?;
    if used.len() != media.len() {
        return Err(Invalid);
    }
    let talk = TalkPreset::new(read_slots(manifest.talk.inserts)?, manifest.talk.mic_db)?;
    Ok(LiveSet::restore(
        manifest.id,
        &manifest.name,
        VocalPreset::Talk(talk),
        songs,
    )?)
}

fn media_entry(media: &LiveMedia) -> MediaEntry {
    let analysis = media.analysis();
    MediaEntry {
        sha256: media.digest().to_string(),
        kind: match media.kind() {
            MediaKind::Wav => KindEntry::Wav,
            MediaKind::Mp3 => KindEntry::Mp3,
            MediaKind::Flac => KindEntry::Flac,
        },
        rate_hz: media.rate_hz(),
        frames: media.frames(),
        analysis: AnalysisEntry {
            key: analysis.key.map(|key| KeyEntry {
                root: key.root,
                mode: match key.mode {
                    KeyMode::Major => ModeEntry::Major,
                    KeyMode::Minor => ModeEntry::Minor,
                },
                estimated: key.estimated,
            }),
            beats: analysis.beats.as_ref().map(|beats| BeatsEntry {
                meter: (beats.meter().numerator(), beats.meter().denominator()),
                first_downbeat: beats.first_downbeat(),
                downbeat_certain: beats.downbeat_certain(),
                ticks: beats.beats().iter().map(|beat| beat.ticks()).collect(),
            }),
        },
    }
}

fn read_media(entry: MediaEntry) -> Result<LiveMedia, LiveStorageError> {
    let beats = match entry.analysis.beats {
        Some(beats) => {
            let meter = Meter::new(beats.meter.0, beats.meter.1).ok_or(Invalid)?;
            let duration = Time::from_frames(entry.frames, entry.rate_hz).map_err(|_| Invalid)?;
            let ticks: Arc<[Time]> = beats.ticks.into_iter().map(Time::from_ticks).collect();
            Some(BeatMap::new(
                meter,
                duration,
                ticks,
                beats.first_downbeat,
                beats.downbeat_certain,
            )?)
        }
        None => None,
    };
    let key = entry.analysis.key.map(|key| SongKey {
        root: key.root,
        mode: match key.mode {
            ModeEntry::Major => KeyMode::Major,
            ModeEntry::Minor => KeyMode::Minor,
        },
        estimated: key.estimated,
    });
    Ok(LiveMedia::new(
        entry.sha256.parse()?,
        match entry.kind {
            KindEntry::Wav => MediaKind::Wav,
            KindEntry::Mp3 => MediaKind::Mp3,
            KindEntry::Flac => MediaKind::Flac,
        },
        entry.rate_hz,
        entry.frames,
        Analysis { key, beats },
    )?)
}

fn song_entry(song: &LiveSong) -> SongEntry {
    let preset = song.preset();
    SongEntry {
        id: song.id().0,
        name: song.name().to_owned(),
        media_sha256: song.media().digest().to_string(),
        semitones: song.semitones(),
        loop_ticks: song
            .loop_range()
            .map(|range| (range.start.ticks(), range.end.ticks())),
        preset: PresetEntry {
            inserts: preset.inserts().iter().map(slot_entry).collect(),
            reverb: preset.reverb().own().to_vec(),
            delay: preset.delay().own().to_vec(),
            initial_scene: preset.initial_scene().0,
            scenes: preset.scenes().iter().map(scene_entry).collect(),
            pitch_engine: Some(engine_entry(preset.pitch())),
        },
    }
}

/// `tuned` says that the format carries the pitch fields, which must then all be there.
fn read_preset(entry: PresetEntry, tuned: bool) -> Result<SongPreset, LiveStorageError> {
    let pitch = match (tuned, entry.pitch_engine) {
        (true, Some(engine)) => read_engine(engine)?,
        (false, None) => PitchEngine::None,
        _ => return Err(Invalid),
    };
    let space = |effect: BuiltInEffect, values: Vec<(u64, f64)>| {
        PluginState::new(PluginKey::BuiltIn(effect), effect.name(), Arc::default())
            .with_own(values.into())
    };
    Ok(SongPreset::new(
        read_slots(entry.inserts)?,
        space(BuiltInEffect::Reverb, entry.reverb),
        space(BuiltInEffect::Delay, entry.delay),
        SceneId(entry.initial_scene),
        entry
            .scenes
            .into_iter()
            .map(|scene| read_scene(scene, tuned))
            .collect::<Result<_, _>>()?,
    )?
    .with_pitch(pitch)?)
}

fn engine_entry(engine: &PitchEngine) -> EngineEntry {
    match engine {
        PitchEngine::None => EngineEntry::None {},
        PitchEngine::BuiltIn => EngineEntry::BuiltIn {},
        PitchEngine::External { slot, bindings } => EngineEntry::External {
            slot: slot.0,
            bindings: bindings
                .iter()
                .map(|binding| BindingEntry {
                    control: binding.control(),
                    address: binding.address(),
                    minimum: binding.minimum(),
                    maximum: binding.maximum(),
                    step: binding.step(),
                    values: binding.values().to_vec(),
                })
                .collect(),
        },
    }
}

fn read_engine(entry: EngineEntry) -> Result<PitchEngine, LiveStorageError> {
    Ok(match entry {
        EngineEntry::None {} => PitchEngine::None,
        EngineEntry::BuiltIn {} => PitchEngine::BuiltIn,
        EngineEntry::External { slot, bindings } => PitchEngine::External {
            slot: SlotId(slot),
            bindings: bindings
                .into_iter()
                .map(|binding| {
                    PitchBinding::new(
                        binding.control,
                        binding.address,
                        binding.minimum,
                        binding.maximum,
                        binding.step,
                        binding.values,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        },
    })
}

fn scene_entry(scene: &Scene) -> SceneEntry {
    SceneEntry {
        id: scene.id.0,
        name: scene.name.as_ref().to_owned(),
        mic_db: scene.mic_db,
        mic_muted: scene.mic_muted,
        backing_db: scene.backing_db,
        backing_muted: scene.backing_muted,
        reverb_send_db: scene.reverb_send_db,
        delay_send_db: scene.delay_send_db,
        bypassed: scene.bypassed.iter().map(|slot| slot.0).collect(),
        pitch: Some(scene.pitch),
    }
}

fn read_scene(entry: SceneEntry, tuned: bool) -> Result<Scene, LiveStorageError> {
    let pitch = match (tuned, entry.pitch) {
        (true, Some(pitch)) => pitch,
        (false, None) => PitchSettings::default(),
        _ => return Err(Invalid),
    };
    let count = entry.bypassed.len();
    let bypassed: BTreeSet<SlotId> = entry.bypassed.into_iter().map(SlotId).collect();
    if bypassed.len() != count {
        return Err(Invalid);
    }
    Ok(Scene {
        id: SceneId(entry.id),
        name: entry.name.into(),
        mic_db: entry.mic_db,
        mic_muted: entry.mic_muted,
        backing_db: entry.backing_db,
        backing_muted: entry.backing_muted,
        reverb_send_db: entry.reverb_send_db,
        delay_send_db: entry.delay_send_db,
        bypassed,
        pitch,
    })
}

fn slot_entry(slot: &RackSlot) -> SlotEntry {
    let plugin = &slot.plugin;
    let id = slot.id.0;
    let name = plugin.name().to_owned();
    let state_base64 = EncodedState::encode(plugin.state());
    let own_values = plugin.own().to_vec();
    match plugin.key() {
        PluginKey::BuiltIn(effect) => SlotEntry::BuiltIn {
            id,
            identity: effect.id().to_owned(),
            name,
            state_base64,
            own_values,
        },
        PluginKey::Clap {
            id: identity,
            version,
            ..
        } => SlotEntry::Clap {
            id,
            identity: identity.as_ref().to_owned(),
            version: version.as_ref().to_owned(),
            name,
            state_base64,
            own_values,
        },
        PluginKey::Vst3 { class, version, .. } => SlotEntry::Vst3 {
            id,
            identity: class.to_string(),
            version: version.as_ref().to_owned(),
            name,
            state_base64,
            own_values,
        },
        PluginKey::AudioUnit { component, version } => SlotEntry::Au {
            id,
            identity: (
                component.component_type,
                component.subtype,
                component.manufacturer,
            ),
            version: *version,
            name,
            state_base64,
            own_values,
        },
    }
}

/// The model checks what each plug-in is allowed to be.
fn read_slots(entries: Vec<SlotEntry>) -> Result<Vec<RackSlot>, LiveStorageError> {
    entries.into_iter().map(read_slot).collect()
}

fn read_slot(entry: SlotEntry) -> Result<RackSlot, LiveStorageError> {
    let (id, key, name, state, own) = match entry {
        SlotEntry::BuiltIn {
            id,
            identity,
            name,
            state_base64,
            own_values,
        } => (
            id,
            PluginKey::BuiltIn(BuiltInEffect::from_id(&identity).ok_or(Invalid)?),
            name,
            state_base64,
            own_values,
        ),
        SlotEntry::Clap {
            id,
            identity,
            version,
            name,
            state_base64,
            own_values,
        } => (
            id,
            PluginKey::Clap {
                id: identity.into(),
                version: version.into(),
                instrument: false,
            },
            name,
            state_base64,
            own_values,
        ),
        SlotEntry::Vst3 {
            id,
            identity,
            version,
            name,
            state_base64,
            own_values,
        } => {
            let class: Vst3Class = identity.parse().map_err(|_| Invalid)?;
            if class.to_string() != identity {
                return Err(Invalid);
            }
            (
                id,
                PluginKey::Vst3 {
                    class,
                    version: version.into(),
                    instrument: false,
                },
                name,
                state_base64,
                own_values,
            )
        }
        SlotEntry::Au {
            id,
            identity: (component_type, subtype, manufacturer),
            version,
            name,
            state_base64,
            own_values,
        } => (
            id,
            PluginKey::AudioUnit {
                component: AuKey::new(component_type, subtype, manufacturer),
                version,
            },
            name,
            state_base64,
            own_values,
        ),
    };
    let state = state.decode().map_err(|_| Invalid)?;
    Ok(RackSlot {
        id: SlotId(id),
        plugin: PluginState::new(key, name, state).with_own(own.into()),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::session::live::{PitchRange, PitchScale, ScaleKind, VibratoShape};

    fn binding(
        control: &str,
        address: u64,
        maximum: f64,
        step: Option<f64>,
        values: Vec<Option<f64>>,
    ) -> PitchBinding {
        let control = serde_json::from_value(json!(control)).unwrap();
        PitchBinding::new(control, address, 0., maximum, step, values).unwrap()
    }

    /// Two songs on one file, a repeat, a scene bypass and one slot of every kind.
    fn set() -> LiveSet {
        let duration = Time::from_frames(480_000, 48_000).unwrap();
        let analysis = Analysis {
            key: Some(SongKey {
                root: 9,
                mode: KeyMode::Minor,
                estimated: true,
            }),
            beats: Some(
                BeatMap::regular(Meter::SixEight, duration, 120., Time::from_ticks(0)).unwrap(),
            ),
        };
        let media = Arc::new(
            LiveMedia::new(
                MediaDigest([0xab; 32]),
                MediaKind::Flac,
                48_000,
                480_000,
                analysis,
            )
            .unwrap(),
        );
        let external = |key| RackSlot {
            id: SlotId::new(),
            plugin: PluginState::new(key, "Effect", vec![0, 1, 255].into())
                .with_own(vec![(3, 0.1)].into()),
        };
        let inserts = vec![
            RackSlot::built_in(BuiltInEffect::Gate).unwrap(),
            external(PluginKey::Clap {
                id: "org.example.effect".into(),
                version: "1.2".into(),
                instrument: false,
            }),
            external(PluginKey::Vst3 {
                class: Vst3Class::new([0xcd; 16]),
                version: "2".into(),
                instrument: false,
            }),
            external(PluginKey::AudioUnit {
                component: AuKey::new(u32::from_be_bytes(*b"aufx"), 1, 2),
                version: 3,
            }),
        ];
        let mut scene = Scene::new("Verse").unwrap();
        scene.mic_db = -3.3;
        scene.reverb_send_db = -12.;
        scene.bypassed.insert(inserts[1].id);
        scene.pitch.enabled = true;
        scene.pitch.scale = PitchScale::Manual {
            root: 2,
            scale: ScaleKind::Major,
        };
        scene.pitch.range = PitchRange::High;
        scene.pitch.reference_tenths_hz = 4421;
        scene.pitch.retune_ms = 0;
        scene.pitch.natural_vibrato = -40;
        scene.pitch.vibrato.shape = VibratoShape::Saw;
        scene.pitch.vibrato.delay_ms = 1200;
        let external_engine = PitchEngine::External {
            slot: inserts[2].id,
            bindings: vec![
                binding(
                    "root",
                    10,
                    11.,
                    Some(1.),
                    (0..12).map(|value| Some(f64::from(value))).collect(),
                ),
                binding(
                    "scale",
                    11,
                    4.,
                    Some(1.),
                    vec![Some(0.), Some(1.), None, None, Some(4.)],
                ),
                binding("retune_ms", 12, 1., None, vec![Some(1.), Some(0.)]),
            ]
            .into(),
        };
        let preset = SongPreset::new(
            inserts,
            BuiltInEffect::Reverb.unit(),
            BuiltInEffect::Delay.unit(),
            scene.id,
            vec![scene],
        )
        .unwrap()
        .with_pitch(external_engine)
        .unwrap();
        let other = {
            let mut scene = Scene::new("Chorus").unwrap();
            scene.mic_db = 2.;
            scene.pitch.include = 1 << 1;
            scene.pitch.remove = 1 << 4;
            scene.pitch.bypass = 1 << 7;
            SongPreset::new(
                vec![RackSlot::built_in(BuiltInEffect::DeEsser).unwrap()],
                BuiltInEffect::Reverb.unit(),
                BuiltInEffect::Delay.unit(),
                scene.id,
                vec![scene],
            )
            .unwrap()
            .with_pitch(PitchEngine::BuiltIn)
            .unwrap()
        };
        let song = |name, semitones, range, preset| {
            LiveSong::restore(
                SongId::new(),
                name,
                Arc::clone(&media),
                semitones,
                range,
                preset,
            )
            .unwrap()
        };
        let range = Time::from_ticks(0)..duration;
        let talk = TalkPreset::new(
            vec![RackSlot::built_in(BuiltInEffect::Compressor).unwrap()],
            1.5,
        )
        .unwrap();
        LiveSet::restore(
            Uuid::new_v4(),
            "Friday",
            VocalPreset::Talk(talk),
            vec![
                song("A", -6, Some(range), preset),
                song("B", 0, None, other),
            ],
        )
        .unwrap()
    }

    fn manifest() -> Value {
        serde_json::from_slice(&encode(&set()).unwrap()).unwrap()
    }

    #[test]
    fn round_trip_keeps_the_document() {
        let set = set();
        let read = decode(&encode(&set).unwrap()).unwrap();
        assert_eq!(read.id(), set.id());
        assert_eq!(read.name(), set.name());
        assert_eq!(read.talk(), set.talk());
        assert_eq!(read.songs(), set.songs());
        assert_eq!(read.revision(), 0);
        assert!(Arc::ptr_eq(
            read.songs()[0].media(),
            read.songs()[1].media()
        ));
    }

    /// What version 1 wrote for the same set.
    fn untuned(mut manifest: Value) -> Value {
        manifest["format_version"] = json!(1);
        for song in manifest["songs"].as_array_mut().unwrap() {
            let preset = song["preset"].as_object_mut().unwrap();
            preset.remove("pitch_engine").unwrap();
            for scene in preset["scenes"].as_array_mut().unwrap() {
                scene.as_object_mut().unwrap().remove("pitch").unwrap();
            }
        }
        manifest
    }

    #[test]
    fn version_1_reads_without_pitch_correction() {
        let read = decode(&serde_json::to_vec(&untuned(manifest())).unwrap()).unwrap();
        for song in read.songs() {
            assert_eq!(*song.preset().pitch(), PitchEngine::None);
            for scene in song.preset().scenes() {
                assert_eq!(scene.pitch, PitchSettings::default());
            }
        }
        assert_eq!(read.revision(), 0);
        let written: Value = serde_json::from_slice(&encode(&read).unwrap()).unwrap();
        assert_eq!(written["format_version"], 2);
        assert_eq!(
            written["songs"][0]["preset"]["pitch_engine"]["kind"],
            "none"
        );
    }

    #[test]
    fn malformed_manifests_are_refused() {
        type Damage = fn(&mut Value);
        let cases: &[(&str, Damage)] = &[
            ("other format", |v| v["format"] = json!("foil")),
            ("newer version", |v| v["format_version"] = json!(3)),
            ("pitch fields in version 1", |v| {
                v["format_version"] = json!(1)
            }),
            ("missing engine", |v| {
                let preset = v["songs"][0]["preset"].as_object_mut().unwrap();
                preset.remove("pitch_engine");
            }),
            ("null engine", |v| {
                v["songs"][0]["preset"]["pitch_engine"] = json!(null)
            }),
            ("unknown engine", |v| {
                v["songs"][1]["preset"]["pitch_engine"]["kind"] = json!("cloud")
            }),
            ("field on a built-in engine", |v| {
                v["songs"][1]["preset"]["pitch_engine"]["slot"] = json!(Uuid::new_v4())
            }),
            ("missing scene pitch", |v| {
                let scene = v["songs"][0]["preset"]["scenes"][0].as_object_mut();
                scene.unwrap().remove("pitch");
            }),
            ("null scene pitch", |v| {
                v["songs"][0]["preset"]["scenes"][0]["pitch"] = json!(null)
            }),
            ("unknown pitch field", |v| {
                v["songs"][0]["preset"]["scenes"][0]["pitch"]["formant"] = json!(1)
            }),
            ("missing pitch field", |v| {
                let pitch = v["songs"][0]["preset"]["scenes"][0]["pitch"].as_object_mut();
                pitch.unwrap().remove("amount");
            }),
            ("unknown vibrato shape", |v| {
                v["songs"][0]["preset"]["scenes"][0]["pitch"]["vibrato"]["shape"] = json!("noise")
            }),
            ("field on a scale without one", |v| {
                v["songs"][1]["preset"]["scenes"][0]["pitch"]["scale"]["root"] = json!(3)
            }),
            ("amount", |v| {
                v["songs"][0]["preset"]["scenes"][0]["pitch"]["amount"] = json!(101)
            }),
            ("reference", |v| {
                v["songs"][0]["preset"]["scenes"][0]["pitch"]["reference_tenths_hz"] = json!(3999)
            }),
            ("manual root", |v| {
                v["songs"][0]["preset"]["scenes"][0]["pitch"]["scale"]["root"] = json!(12)
            }),
            ("mask above the octave", |v| {
                v["songs"][1]["preset"]["scenes"][0]["pitch"]["include"] = json!(1 << 12)
            }),
            ("overlapping masks", |v| {
                v["songs"][1]["preset"]["scenes"][0]["pitch"]["include"] = json!(1 << 4)
            }),
            ("ghost engine slot", |v| {
                v["songs"][0]["preset"]["pitch_engine"]["slot"] = json!(Uuid::new_v4())
            }),
            ("built-in engine slot", |v| {
                v["songs"][0]["preset"]["pitch_engine"]["slot"] =
                    v["songs"][0]["preset"]["inserts"][0]["id"].clone()
            }),
            ("bypassed engine slot", |v| {
                v["songs"][0]["preset"]["pitch_engine"]["slot"] =
                    v["songs"][0]["preset"]["inserts"][1]["id"].clone()
            }),
            ("duplicate address", |v| {
                v["songs"][0]["preset"]["pitch_engine"]["bindings"][2]["address"] = json!(10)
            }),
            ("duplicate control", |v| {
                let bindings = &mut v["songs"][0]["preset"]["pitch_engine"]["bindings"];
                let mut copy = bindings[2].clone();
                copy["address"] = json!(99);
                bindings.as_array_mut().unwrap().push(copy);
            }),
            ("root without scale", |v| {
                let bindings = &mut v["songs"][0]["preset"]["pitch_engine"]["bindings"];
                bindings.as_array_mut().unwrap().remove(1);
            }),
            ("empty binding range", |v| {
                v["songs"][0]["preset"]["pitch_engine"]["bindings"][2]["maximum"] = json!(0)
            }),
            ("binding step", |v| {
                v["songs"][0]["preset"]["pitch_engine"]["bindings"][0]["step"] = json!(0)
            }),
            ("missing binding step", |v| {
                let binding =
                    v["songs"][0]["preset"]["pitch_engine"]["bindings"][2].as_object_mut();
                binding.unwrap().remove("step");
            }),
            ("value outside the binding", |v| {
                v["songs"][0]["preset"]["pitch_engine"]["bindings"][2]["values"][0] = json!(2)
            }),
            ("unknown field", |v| v["device"] = json!("mic")),
            ("unknown song field", |v| {
                v["songs"][0]["playing"] = json!(true)
            }),
            ("unknown slot field", |v| {
                v["songs"][0]["preset"]["inserts"][1]["path"] = json!("/tmp/a")
            }),
            ("unknown slot kind", |v| {
                v["songs"][0]["preset"]["inserts"][1]["kind"] = json!("vst2")
            }),
            ("uppercase digest", |v| {
                let digest = "AB".repeat(32);
                v["media"][0]["sha256"] = json!(digest);
                v["songs"][0]["media_sha256"] = json!(digest);
                v["songs"][1]["media_sha256"] = json!(digest);
            }),
            ("path as digest", |v| {
                v["media"][0]["sha256"] = json!("../secret")
            }),
            ("duplicate media", |v| {
                let copy = v["media"][0].clone();
                v["media"].as_array_mut().unwrap().push(copy);
            }),
            ("unused media", |v| {
                let mut copy = v["media"][0].clone();
                copy["sha256"] = json!("00".repeat(32));
                v["media"].as_array_mut().unwrap().push(copy);
            }),
            ("missing media", |v| v["media"] = json!([])),
            ("duplicate song id", |v| {
                v["songs"][1]["id"] = v["songs"][0]["id"].clone()
            }),
            ("transpose", |v| v["songs"][0]["semitones"] = json!(7)),
            ("reversed loop", |v| {
                v["songs"][0]["loop_ticks"] = json!([5, 1])
            }),
            ("meter", |v| {
                v["media"][0]["analysis"]["beats"]["meter"] = json!([5, 4])
            }),
            ("beat order", |v| {
                v["media"][0]["analysis"]["beats"]["ticks"][1] = json!(0)
            }),
            ("key root", |v| {
                v["media"][0]["analysis"]["key"]["root"] = json!(12)
            }),
            ("frames", |v| v["media"][0]["frames"] = json!(0)),
            ("initial scene", |v| {
                v["songs"][0]["preset"]["initial_scene"] = json!(Uuid::new_v4())
            }),
            ("no scenes", |v| {
                v["songs"][0]["preset"]["scenes"] = json!([])
            }),
            ("dangling bypass", |v| {
                v["songs"][0]["preset"]["scenes"][0]["bypassed"] = json!([Uuid::new_v4()])
            }),
            ("repeated bypass", |v| {
                let bypassed = &mut v["songs"][0]["preset"]["scenes"][0]["bypassed"];
                let slot = bypassed[0].clone();
                bypassed.as_array_mut().unwrap().push(slot);
            }),
            ("gain", |v| {
                v["songs"][0]["preset"]["scenes"][0]["mic_db"] = json!(1e40)
            }),
            ("incomplete reverb", |v| {
                v["songs"][0]["preset"]["reverb"] = json!([])
            }),
            ("state text", |v| {
                v["songs"][0]["preset"]["inserts"][1]["state_base64"] = json!("?")
            }),
            ("lowercase class", |v| {
                v["songs"][0]["preset"]["inserts"][2]["identity"] = json!("cd".repeat(16))
            }),
            ("instrument", |v| {
                v["songs"][0]["preset"]["inserts"][3]["identity"][0] =
                    json!(u32::from_be_bytes(*b"aumu"))
            }),
            ("unknown built-in", |v| {
                v["talk"]["inserts"][0]["identity"] = json!("chorus")
            }),
            ("external talk insert", |v| {
                v["talk"]["inserts"] = json!([v["songs"][0]["preset"]["inserts"][1]])
            }),
        ];
        let original = manifest();
        for (case, damage) in cases {
            let mut value = original.clone();
            damage(&mut value);
            assert_ne!(value, original, "{case} changed nothing");
            assert!(
                decode(&serde_json::to_vec(&value).unwrap()).is_err(),
                "{case} was accepted"
            );
        }
    }

    #[test]
    fn broken_text_is_refused() {
        let bytes = encode(&set()).unwrap();
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
        assert!(decode(&[bytes.as_slice(), b"{}"].concat()).is_err());
        let repeated =
            String::from_utf8(bytes)
                .unwrap()
                .replacen("\"name\":", "\"name\":\"x\",\"name\":", 1);
        assert!(decode(repeated.as_bytes()).is_err());
    }
}
