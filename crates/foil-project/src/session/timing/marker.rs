use std::{collections::HashSet, sync::Arc};

use uuid::Uuid;

use crate::{
    session::EditError,
    time::{TempoMap, Time},
};

const MAX_MARKERS: usize = 4_096;
const MAX_NAME_CHARS: usize = 128;

/// What marker positions stay fixed to when the tempo changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MarkerBase {
    /// Positions are pulses.
    #[default]
    Musical,
    /// Positions are ticks.
    Seconds,
}

/// A named section start.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Marker {
    id: Uuid,
    name: Arc<str>,
    at: u64,
}

impl Marker {
    /// The name is trimmed and must keep 1..=128 characters, none of them control characters.
    pub fn new(id: Uuid, name: Arc<str>, at: u64) -> Result<Self, EditError> {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > MAX_NAME_CHARS
            || trimmed.chars().any(char::is_control)
        {
            return Err(EditError::InvalidMarker);
        }
        let name = if trimmed.len() == name.len() {
            name
        } else {
            Arc::from(trimmed)
        };
        Ok(Self { id, name, at })
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// A pulse or a tick, according to the base of the track.
    pub fn at(&self) -> u64 {
        self.at
    }
}

/// Markers of a song in position order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MarkerTrack {
    base: MarkerBase,
    items: Arc<[Marker]>,
}

impl Default for MarkerTrack {
    fn default() -> Self {
        Self {
            base: MarkerBase::default(),
            items: Arc::from([]),
        }
    }
}

impl MarkerTrack {
    /// Orders the markers by position. IDs and positions must be unique; names may repeat.
    pub fn new(base: MarkerBase, mut markers: Vec<Marker>) -> Result<Self, EditError> {
        if markers.len() > MAX_MARKERS {
            return Err(EditError::InvalidMarker);
        }
        markers.sort_unstable_by_key(|marker| marker.at);
        let mut ids = HashSet::with_capacity(markers.len());
        if markers.windows(2).any(|pair| pair[0].at == pair[1].at)
            || !markers.iter().all(|marker| ids.insert(marker.id))
        {
            return Err(EditError::InvalidMarker);
        }
        Ok(Self {
            base,
            items: markers.into(),
        })
    }

    pub fn base(&self) -> MarkerBase {
        self.base
    }

    pub fn items(&self) -> &[Marker] {
        &self.items
    }

    /// Converts every position through `map`. Fails without a partial result when two
    /// markers round to the same position.
    pub fn with_base(&self, base: MarkerBase, map: &TempoMap) -> Result<Self, EditError> {
        if base == self.base {
            return Ok(self.clone());
        }
        let markers = self
            .items
            .iter()
            .map(|marker| {
                Ok(Marker {
                    at: converted(self.base, marker.at, map)?,
                    ..marker.clone()
                })
            })
            .collect::<Result<_, EditError>>()?;
        Self::new(base, markers)
    }

    /// Checks that every position is representable on `map`.
    pub fn validate(&self, map: &TempoMap) -> Result<(), EditError> {
        // Positions are ordered and conversion is monotonic, so the last one bounds them all.
        if let Some(last) = self.items.last() {
            converted(self.base, last.at, map)?;
        }
        Ok(())
    }
}

/// `at` on the other base.
fn converted(from: MarkerBase, at: u64, map: &TempoMap) -> Result<u64, EditError> {
    match from {
        MarkerBase::Musical => map.time_at_pulse(at).map(Time::ticks),
        MarkerBase::Seconds => map.pulse_at(Time::from_ticks(at)),
    }
    .map_err(EditError::InvalidTiming)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::TimeError;

    fn marker(id: u128, name: &str, at: u64) -> Marker {
        Marker::new(Uuid::from_u128(id), name.into(), at).unwrap()
    }

    #[test]
    fn tempo_map_markers_reject_invalid_names_and_duplicates() {
        let long = "가".repeat(MAX_NAME_CHARS + 1);
        for name in ["", "  ", "a\nb", long.as_str()] {
            assert!(
                matches!(
                    Marker::new(Uuid::from_u128(1), name.into(), 0),
                    Err(EditError::InvalidMarker)
                ),
                "{name:?}"
            );
        }
        assert_eq!(marker(1, " 후렴 ", 0).name(), "후렴");
        assert_eq!(marker(1, &long[..long.len() - 3], 0).at(), 0);
        for markers in [
            vec![marker(1, "a", 0), marker(1, "b", 1)],
            vec![marker(1, "a", 5), marker(2, "b", 5)],
            (0..=MAX_MARKERS as u64)
                .map(|i| marker(u128::from(i), "a", i))
                .collect(),
        ] {
            assert!(matches!(
                MarkerTrack::new(MarkerBase::Musical, markers),
                Err(EditError::InvalidMarker)
            ));
        }
    }

    #[test]
    fn tempo_map_markers_convert_all_or_nothing() {
        let map = TempoMap::audio();
        let track = MarkerTrack::new(
            MarkerBase::Musical,
            vec![marker(2, "b", 1920), marker(1, "a", 960)],
        )
        .unwrap();
        let seconds = track.with_base(MarkerBase::Seconds, &map).unwrap();
        let positions: Vec<_> = seconds.items().iter().map(Marker::at).collect();
        assert_eq!(positions, [14_112_000, 28_224_000]);
        assert_eq!(seconds.with_base(MarkerBase::Musical, &map).unwrap(), track);

        let close = MarkerTrack::new(
            MarkerBase::Seconds,
            vec![marker(1, "a", 0), marker(2, "b", 1)],
        )
        .unwrap();
        assert!(matches!(
            close.with_base(MarkerBase::Musical, &map),
            Err(EditError::InvalidMarker)
        ));

        let far = MarkerTrack::new(MarkerBase::Musical, vec![marker(1, "a", u64::MAX)]).unwrap();
        assert!(matches!(
            far.validate(&map),
            Err(EditError::InvalidTiming(TimeError::Overflow))
        ));
    }
}
