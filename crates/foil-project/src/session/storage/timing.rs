//! Stored form of a song's tempo map and markers, and of the root tempo view.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{StorageError, present};
use crate::session::timing::{Marker, MarkerBase, MarkerTrack};
use crate::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};

const INVALID_MAP: StorageError = StorageError::Invalid("invalid tempo map");
const INVALID_MARKERS: StorageError = StorageError::Invalid("invalid markers");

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
        Some(Self {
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
        let points = entry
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
        let meters = entry
            .meters
            .into_iter()
            .map(|meter| MeterChange::new(meter.bar, meter.numerator, meter.denominator))
            .collect::<Result<_, _>>()
            .map_err(|_| INVALID_MAP)?;
        let map = TempoMap::new(points, meters).map_err(|_| INVALID_MAP)?;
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
