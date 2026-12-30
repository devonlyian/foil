//! Stored form of a song's tempo map, markers and audio timing, and of the root tempo view.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{StorageError, present};
use crate::session::timing::{
    AudioAnchor, AudioPlacement, AudioTempo, BeatAnchor, FileTiming, Marker, MarkerBase,
    MarkerTrack, PinnedWarp,
};
use crate::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Time, Transition};

const INVALID_MAP: StorageError = StorageError::Invalid("invalid tempo map");
const INVALID_MARKERS: StorageError = StorageError::Invalid("invalid markers");
const INVALID_AUDIO: StorageError = StorageError::Invalid("invalid audio timing");
const UNIT_SPEED: u32 = 1_000_000;

/// The visible BPM range of the tempo lane.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TempoViewEntry {
    min: u16,
    max: u16,
}

impl TempoViewEntry {
    pub(super) fn capture((min, max): (u16, u16)) -> Self {
        Self { min, max }
    }

    pub(super) fn open(self) -> Result<(u16, u16), StorageError> {
        if self.min == 0 || self.min >= self.max {
            return Err(StorageError::Invalid("invalid tempo view"));
        }
        Ok((self.min, self.max))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TimingEntry {
    tempos: Vec<TempoEntry>,
    meters: Vec<MeterEntry>,
    markers: MarkersEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TempoEntry {
    pulse: u64,
    nano_bpm: u64,
    transition: TransitionEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum TransitionEntry {
    Hold,
    Ramp {
        bend: i8,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        end_nano_bpm: Option<u64>,
    },
    Section {
        bend: i8,
        from_ppb: u32,
        to_ppb: u32,
        end_nano_bpm: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MeterEntry {
    bar: u64,
    numerator: u8,
    denominator: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkersEntry {
    base: BaseEntry,
    items: Vec<MarkerEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BaseEntry {
    Musical,
    Seconds,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkerEntry {
    id: Uuid,
    name: String,
    at: u64,
}

/// The whole-number tempo that older fields keep beside the map.
pub(super) fn initial_bpm(map: &TempoMap) -> u16 {
    map.initial_rate().bpm().round() as u16
}

// Stored values are whole nano BPM, far below the precision `f64` loses.
fn rate(nano_bpm: u64) -> Result<TempoRate, StorageError> {
    TempoRate::from_bpm(nano_bpm as f64 / 1e9).map_err(|_| INVALID_MAP)
}

impl TimingEntry {
    /// `None` when the integer `tempo_bpm` field says everything, which keeps older digests.
    pub(super) fn capture(map: &TempoMap, markers: &MarkerTrack) -> Option<Self> {
        let base = match markers.base() {
            MarkerBase::Musical => BaseEntry::Musical,
            MarkerBase::Seconds => BaseEntry::Seconds,
        };
        if base == BaseEntry::Musical
            && markers.items().is_empty()
            && *map == TempoMap::with_bpm(initial_bpm(map))
        {
            return None;
        }
        let MapEntry { tempos, meters } = MapEntry::capture(map);
        Some(Self {
            tempos,
            meters,
            markers: MarkersEntry {
                base,
                items: markers
                    .items()
                    .iter()
                    .map(|marker| MarkerEntry {
                        id: marker.id(),
                        name: marker.name().to_owned(),
                        at: marker.at(),
                    })
                    .collect(),
            },
        })
    }

    /// Restores the song timing from the integer tempo and the optional detailed record.
    pub(super) fn open(
        entry: Option<Self>,
        tempo_bpm: u16,
    ) -> Result<(TempoMap, MarkerTrack), StorageError> {
        let Some(entry) = entry else {
            return Ok((TempoMap::with_bpm(tempo_bpm), MarkerTrack::default()));
        };
        let map = MapEntry {
            tempos: entry.tempos,
            meters: entry.meters,
        }
        .open()?;
        if initial_bpm(&map) != tempo_bpm {
            return Err(INVALID_MAP);
        }
        let base = match entry.markers.base {
            BaseEntry::Musical => MarkerBase::Musical,
            BaseEntry::Seconds => MarkerBase::Seconds,
        };
        let items = entry
            .markers
            .items
            .into_iter()
            .map(|marker| {
                // `Marker::new` trims; a stored name must already be trimmed.
                if marker.name.trim().len() != marker.name.len() {
                    return Err(INVALID_MARKERS);
                }
                Marker::new(marker.id, marker.name.into(), marker.at).map_err(|_| INVALID_MARKERS)
            })
            .collect::<Result<_, _>>()?;
        let markers = MarkerTrack::new(base, items)
            .and_then(|markers| markers.validate(&map).map(|()| markers))
            .map_err(|_| INVALID_MARKERS)?;
        Ok((map, markers))
    }
}

/// A tempo map without markers: the clock that recorded or pasted audio was made against.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MapEntry {
    tempos: Vec<TempoEntry>,
    meters: Vec<MeterEntry>,
}

impl MapEntry {
    fn capture(map: &TempoMap) -> Self {
        Self {
            tempos: map
                .points()
                .iter()
                .map(|point| TempoEntry {
                    pulse: point.pulse(),
                    nano_bpm: point.rate().nano_bpm(),
                    transition: match point.transition() {
                        Transition::Hold => TransitionEntry::Hold,
                        Transition::Ramp { bend, end } => TransitionEntry::Ramp {
                            bend,
                            end_nano_bpm: end.map(TempoRate::nano_bpm),
                        },
                        Transition::Section {
                            bend,
                            from_ppb,
                            to_ppb,
                            end,
                        } => TransitionEntry::Section {
                            bend,
                            from_ppb,
                            to_ppb,
                            end_nano_bpm: end.nano_bpm(),
                        },
                    },
                })
                .collect(),
            meters: map
                .meters()
                .iter()
                .map(|meter| MeterEntry {
                    bar: meter.bar(),
                    numerator: meter.numerator(),
                    denominator: meter.denominator(),
                })
                .collect(),
        }
    }

    fn open(self) -> Result<TempoMap, StorageError> {
        let points = self
            .tempos
            .into_iter()
            .map(|point| {
                let transition = match point.transition {
                    TransitionEntry::Hold => Transition::Hold,
                    TransitionEntry::Ramp { bend, end_nano_bpm } => Transition::Ramp {
                        bend,
                        end: end_nano_bpm.map(rate).transpose()?,
                    },
                    TransitionEntry::Section {
                        bend,
                        from_ppb,
                        to_ppb,
                        end_nano_bpm,
                    } => Transition::Section {
                        bend,
                        from_ppb,
                        to_ppb,
                        end: rate(end_nano_bpm)?,
                    },
                };
                Ok(TempoPoint::new(
                    point.pulse,
                    rate(point.nano_bpm)?,
                    transition,
                ))
            })
            .collect::<Result<_, StorageError>>()?;
        let meters = self
            .meters
            .into_iter()
            .map(|meter| MeterChange::new(meter.bar, meter.numerator, meter.denominator))
            .collect::<Result<_, _>>()
            .map_err(|_| INVALID_MAP)?;
        TempoMap::new(points, meters).map_err(|_| INVALID_MAP)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TempoModeEntry {
    Fixed,
    Follow,
    Stretch,
}

impl TempoModeEntry {
    /// `None` for the default, which keeps older digests.
    pub(super) fn capture(mode: AudioTempo) -> Option<Self> {
        match mode {
            AudioTempo::Fixed => None,
            AudioTempo::Follow => Some(Self::Follow),
            AudioTempo::Stretch => Some(Self::Stretch),
        }
    }
}

impl From<TempoModeEntry> for AudioTempo {
    fn from(mode: TempoModeEntry) -> Self {
        match mode {
            TempoModeEntry::Fixed => Self::Fixed,
            TempoModeEntry::Follow => Self::Follow,
            TempoModeEntry::Stretch => Self::Stretch,
        }
    }
}

/// The distinct maps of one song, which its audio timing refers to by index.
#[derive(Default)]
pub(super) struct SourceMaps {
    maps: Vec<TempoMap>,
    /// Index by the cached digest, so a song with many recording clocks does not compare them all.
    indices: HashMap<[u8; 32], usize>,
}

impl SourceMaps {
    fn index(&mut self, map: &TempoMap) -> usize {
        *self.indices.entry(map.digest()).or_insert_with(|| {
            self.maps.push(map.clone());
            self.maps.len() - 1
        })
    }

    pub(super) fn finish(self) -> Option<Vec<MapEntry>> {
        (!self.maps.is_empty()).then(|| self.maps.iter().map(MapEntry::capture).collect())
    }
}

/// The opened `source_maps` of one song. Each must be distinct and referred to.
#[derive(Default)]
pub(super) struct LoadedMaps {
    maps: Vec<TempoMap>,
    used: Vec<bool>,
}

impl LoadedMaps {
    pub(super) fn open(entries: Option<Vec<MapEntry>>) -> Result<Self, StorageError> {
        let maps = entries
            .into_iter()
            .flatten()
            .map(MapEntry::open)
            .collect::<Result<Vec<_>, _>>()?;
        if maps.iter().collect::<HashSet<_>>().len() != maps.len() {
            return Err(INVALID_AUDIO);
        }
        let used = vec![false; maps.len()];
        Ok(Self { maps, used })
    }

    fn get(&mut self, index: usize) -> Result<TempoMap, StorageError> {
        let map = self.maps.get(index).ok_or(INVALID_AUDIO)?.clone();
        self.used[index] = true;
        Ok(map)
    }

    pub(super) fn finish(self) -> Result<(), StorageError> {
        if self.used.into_iter().all(|used| used) {
            Ok(())
        } else {
            Err(INVALID_AUDIO)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum FileTimingEntry {
    Constant(u64),
    /// `[source_ticks, pulse]` per beat.
    Grid(Vec<(u64, u64)>),
    Recorded {
        map: usize,
        song_start: u64,
        source_start: u64,
    },
}

impl FileTimingEntry {
    pub(super) fn capture(timing: &FileTiming, maps: &mut SourceMaps) -> Self {
        match timing {
            FileTiming::Constant(rate) => Self::Constant(rate.nano_bpm()),
            FileTiming::Grid(anchors) => Self::Grid(
                anchors
                    .iter()
                    .map(|anchor| (anchor.source().ticks(), anchor.pulse()))
                    .collect(),
            ),
            FileTiming::Recorded {
                map,
                song_start,
                source_start,
            } => Self::Recorded {
                map: maps.index(map),
                song_start: song_start.ticks(),
                source_start: source_start.ticks(),
            },
        }
    }

    pub(super) fn open(self, maps: &mut LoadedMaps) -> Result<FileTiming, StorageError> {
        let timing = match self {
            Self::Constant(nano_bpm) => FileTiming::Constant(rate(nano_bpm)?),
            Self::Grid(anchors) => FileTiming::Grid(
                anchors
                    .into_iter()
                    .map(|(source, pulse)| BeatAnchor::new(Time::from_ticks(source), pulse))
                    .collect(),
            ),
            Self::Recorded {
                map,
                song_start,
                source_start,
            } => FileTiming::Recorded {
                map: maps.get(map)?,
                song_start: Time::from_ticks(song_start),
                source_start: Time::from_ticks(source_start),
            },
        };
        timing.validate().map_err(|_| INVALID_AUDIO)?;
        Ok(timing)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum AnchorEntry {
    TimeTicks(u64),
    QuarterQ32(u64),
    Pinned {
        map: usize,
        original_start_ticks: u64,
        start_ticks: u64,
        speed_ppm: u32,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        file: Option<FileTimingEntry>,
    },
}

/// Left out for audio that keeps its start in seconds and plays its own length at 1x.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlacementEntry {
    source_end_ticks: u64,
    anchor: AnchorEntry,
    speed_ppm: u32,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    take_timing: Option<FileTimingEntry>,
}

impl PlacementEntry {
    pub(super) fn capture(
        placement: &AudioPlacement,
        time: &Range<Time>,
        maps: &mut SourceMaps,
    ) -> Option<Self> {
        let source = placement.source();
        if placement.take_timing().is_none()
            && placement.speed_ppm() == UNIT_SPEED
            && *placement.anchor() == AudioAnchor::Time(time.start)
            && source.end.ticks() - source.start.ticks() == time.end.ticks() - time.start.ticks()
        {
            return None;
        }
        let anchor = match placement.anchor() {
            AudioAnchor::Time(time) => AnchorEntry::TimeTicks(time.ticks()),
            AudioAnchor::Quarter(quarter) => AnchorEntry::QuarterQ32(*quarter),
            AudioAnchor::Pinned { start, warp } => AnchorEntry::Pinned {
                map: maps.index(warp.map()),
                original_start_ticks: warp.original_start().ticks(),
                start_ticks: start.ticks(),
                speed_ppm: warp.speed_ppm(),
                file: warp.file().map(|file| FileTimingEntry::capture(file, maps)),
            },
        };
        Some(Self {
            source_end_ticks: source.end.ticks(),
            anchor,
            speed_ppm: placement.speed_ppm(),
            take_timing: placement
                .take_timing()
                .map(|timing| FileTimingEntry::capture(timing, maps)),
        })
    }

    /// The end of the source range of a stored clip or take. `None` if it has no length.
    pub(super) fn source_end(
        entry: Option<&Self>,
        start_ticks: u64,
        end_ticks: u64,
        source_start_ticks: u64,
    ) -> Option<u64> {
        let length = end_ticks.checked_sub(start_ticks).filter(|&len| len > 0)?;
        match entry {
            Some(entry) => Some(entry.source_end_ticks),
            None => source_start_ticks.checked_add(length),
        }
        .filter(|&end| end > source_start_ticks)
    }

    pub(super) fn open(
        entry: Option<Self>,
        start_ticks: u64,
        end_ticks: u64,
        source_start_ticks: u64,
        maps: &mut LoadedMaps,
    ) -> Result<AudioPlacement, StorageError> {
        let end = Self::source_end(entry.as_ref(), start_ticks, end_ticks, source_start_ticks)
            .ok_or(INVALID_AUDIO)?;
        let source = Time::from_ticks(source_start_ticks)..Time::from_ticks(end);
        let (anchor, take_timing, speed_ppm) = match entry {
            None => (
                AudioAnchor::Time(Time::from_ticks(start_ticks)),
                None,
                UNIT_SPEED,
            ),
            Some(entry) => {
                let anchor = match entry.anchor {
                    AnchorEntry::TimeTicks(ticks) => AudioAnchor::Time(Time::from_ticks(ticks)),
                    AnchorEntry::QuarterQ32(quarter) => AudioAnchor::Quarter(quarter),
                    AnchorEntry::Pinned {
                        map,
                        original_start_ticks,
                        start_ticks,
                        speed_ppm,
                        file,
                    } => {
                        let map = maps.get(map)?;
                        let file = file.map(|file| file.open(maps)).transpose()?;
                        let warp = PinnedWarp::new(
                            map,
                            Time::from_ticks(original_start_ticks),
                            file,
                            speed_ppm,
                        )
                        .map_err(|_| INVALID_AUDIO)?;
                        AudioAnchor::Pinned {
                            start: Time::from_ticks(start_ticks),
                            warp: Arc::new(warp),
                        }
                    }
                };
                let take_timing = entry
                    .take_timing
                    .map(|timing| timing.open(maps))
                    .transpose()?;
                (anchor, take_timing, entry.speed_ppm)
            }
        };
        AudioPlacement::new(source, anchor, take_timing, speed_ppm).map_err(|_| INVALID_AUDIO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempo_map_pinned_and_recorded_placements_share_one_stored_map() {
        let map = TempoMap::with_bpm(97);
        let recorded = FileTiming::Recorded {
            map: map.clone(),
            song_start: Time::from_ticks(10),
            source_start: Time::from_ticks(0),
        };
        let pinned =
            PinnedWarp::new(map, Time::from_ticks(10), Some(recorded.clone()), 500_000).unwrap();
        let time = Time::from_ticks(100)..Time::from_ticks(300);
        let placement = AudioPlacement::new(
            Time::from_ticks(0)..Time::from_ticks(400),
            AudioAnchor::Pinned {
                start: time.start,
                warp: Arc::new(pinned),
            },
            Some(recorded),
            UNIT_SPEED,
        )
        .unwrap();

        let mut maps = SourceMaps::default();
        let entry = PlacementEntry::capture(&placement, &time, &mut maps);
        let entries = maps.finish().unwrap();
        assert_eq!(entries.len(), 1);
        let mut maps = LoadedMaps::open(Some(entries)).unwrap();
        let opened = PlacementEntry::open(entry, 100, 300, 0, &mut maps).unwrap();
        maps.finish().unwrap();
        assert_eq!(opened, placement);
    }
}
