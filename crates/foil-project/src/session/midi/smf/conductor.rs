//! Global events of a file and the song timing they describe.

use uuid::Uuid;

use super::{MICROS_PER_MINUTE, MidiFileError};
use crate::{
    session::timing::{Marker, MarkerBase, MarkerTrack},
    time::{MeterChange, TempoMap, TempoPoint, TempoRate, TimeError, Transition},
};

const MAX_TIMING_EVENTS: usize = 65_536;
const MAX_MARKERS: usize = 4_096;

/// The tempo, time signatures and markers that a file can replace in a song.
#[derive(Clone, Debug)]
pub struct Conductor {
    tempo: TempoMap,
    markers: MarkerTrack,
}

impl Conductor {
    pub fn tempo(&self) -> &TempoMap {
        &self.tempo
    }

    pub fn markers(&self) -> &MarkerTrack {
        &self.markers
    }
}

/// Global events of every track, as `(tick, value)`.
#[derive(Default)]
pub(super) struct Globals<'a> {
    pub(super) tempos: Vec<(u64, u32)>,
    /// Numerator and denominator exponent.
    pub(super) meters: Vec<(u64, (u8, u8))>,
    pub(super) markers: Vec<(u64, &'a [u8])>,
}

impl Globals<'_> {
    /// Orders by tick. Events at one tick keep their track and file order.
    pub(super) fn sort(&mut self) {
        self.tempos.sort_by_key(|event| event.0);
        self.meters.sort_by_key(|event| event.0);
        self.markers.sort_by_key(|event| event.0);
    }

    /// `None` when the file has no global event. The events must be sorted.
    pub(super) fn conductor(
        &self,
        to_pulse: impl Fn(u64) -> Result<u64, MidiFileError>,
    ) -> Result<Option<Conductor>, MidiFileError> {
        if self.tempos.is_empty() && self.meters.is_empty() && self.markers.is_empty() {
            return Ok(None);
        }
        let tempos = unique(&self.tempos, &to_pulse, MAX_TIMING_EVENTS, || {
            MidiFileError::ConflictingTempo
        })?;
        let meters = unique(&self.meters, &to_pulse, MAX_TIMING_EVENTS, || {
            MidiFileError::ConflictingTimeSignature
        })?;
        let markers = unique(&self.markers, &to_pulse, MAX_MARKERS, || {
            MidiFileError::ConflictingMarker
        })?;
        let tempo =
            TempoMap::new(points(&tempos)?, meter_changes(&meters)?).map_err(
                |error| match error {
                    TimeError::MapLimit => MidiFileError::TimingLimit,
                    TimeError::Overflow => MidiFileError::Delta,
                    _ => MidiFileError::Tempo,
                },
            )?;
        let markers = markers
            .into_iter()
            .map(|(pulse, name)| {
                let name = std::str::from_utf8(name).map_err(|_| MidiFileError::MarkerName)?;
                Marker::new(Uuid::new_v4(), name.into(), pulse)
                    .map_err(|_| MidiFileError::MarkerName)
            })
            .collect::<Result<_, _>>()?;
        // Count, positions and IDs are already unique and within bounds.
        let markers = MarkerTrack::new(MarkerBase::Musical, markers)
            .map_err(|_| MidiFileError::ConflictingMarker)?;
        Ok(Some(Conductor { tempo, markers }))
    }
}

/// Converts to pulses and merges equal values. Different values at one pulse cannot be kept.
fn unique<T: Copy + PartialEq>(
    events: &[(u64, T)],
    to_pulse: impl Fn(u64) -> Result<u64, MidiFileError>,
    limit: usize,
    conflict: impl Fn() -> MidiFileError,
) -> Result<Vec<(u64, T)>, MidiFileError> {
    let mut result: Vec<(u64, T)> = Vec::new();
    for &(tick, value) in events {
        let pulse = to_pulse(tick)?;
        match result.last() {
            Some(&(previous, kept)) if previous == pulse => {
                if kept != value {
                    return Err(conflict());
                }
            }
            _ if result.len() == limit => return Err(MidiFileError::TimingLimit),
            _ => result.push((pulse, value)),
        }
    }
    Ok(result)
}

/// A whole BPM that writes the same microseconds is what the file meant.
fn rate(micros: u32) -> Result<TempoRate, MidiFileError> {
    let exact = f64::from(MICROS_PER_MINUTE) / f64::from(micros);
    let whole = exact.round();
    let same = (f64::from(MICROS_PER_MINUTE) / whole).round() == f64::from(micros);
    TempoRate::from_bpm(if same { whole } else { exact }).map_err(|_| MidiFileError::Tempo)
}

fn points(tempos: &[(u64, u32)]) -> Result<Vec<TempoPoint>, MidiFileError> {
    let mut points = Vec::with_capacity(tempos.len() + 1);
    if tempos.first().is_none_or(|&(pulse, _)| pulse != 0) {
        points.push(TempoPoint::new(0, rate(500_000)?, Transition::Hold));
    }
    for &(pulse, micros) in tempos {
        points.push(TempoPoint::new(pulse, rate(micros)?, Transition::Hold));
    }
    Ok(points)
}

/// Numbers the bar of each change. A change inside a bar cannot be kept.
fn meter_changes(meters: &[(u64, (u8, u8))]) -> Result<Vec<MeterChange>, MidiFileError> {
    let change = |bar, (numerator, exponent): (u8, u8)| {
        1u8.checked_shl(u32::from(exponent))
            .and_then(|denominator| MeterChange::new(bar, numerator, denominator).ok())
            .ok_or(MidiFileError::UnsupportedTimeSignature)
    };
    let mut last = change(1, (4, 2))?;
    let mut start = 0;
    let mut changes = Vec::with_capacity(meters.len() + 1);
    if meters.first().is_none_or(|&(pulse, _)| pulse != 0) {
        changes.push(last);
    }
    for &(pulse, meter) in meters {
        let length: u64 = pulse - start;
        if !length.is_multiple_of(last.bar_pulses()) {
            return Err(MidiFileError::TimeSignaturePosition);
        }
        last = change(last.bar() + length / last.bar_pulses(), meter)?;
        start = pulse;
        changes.push(last);
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::super::{MidiImport, read_smf};
    use super::*;

    /// Each event is a delta followed by its bytes.
    fn file(ppq: u16, tracks: &[Vec<u8>]) -> MidiImport {
        read_smf(&bytes(ppq, tracks)).unwrap()
    }

    fn bytes(ppq: u16, tracks: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = b"MThd\0\0\0\x06\0\x01".to_vec();
        bytes.extend((tracks.len() as u16).to_be_bytes());
        bytes.extend(ppq.to_be_bytes());
        for track in tracks {
            bytes.extend(b"MTrk");
            bytes.extend((track.len() as u32 + 4).to_be_bytes());
            bytes.extend(track);
            bytes.extend([0, 0xff, 0x2f, 0]);
        }
        bytes
    }

    fn event(delta: &[u8], kind: u8, data: &[u8]) -> Vec<u8> {
        let mut event = delta.to_vec();
        event.extend([0xff, kind, data.len() as u8]);
        event.extend(data);
        event
    }

    fn tempo(delta: &[u8], micros: u32) -> Vec<u8> {
        event(delta, 0x51, &micros.to_be_bytes()[1..])
    }

    fn meter(delta: &[u8], numerator: u8, exponent: u8) -> Vec<u8> {
        event(delta, 0x58, &[numerator, exponent, 24, 8])
    }

    fn marker(delta: &[u8], name: &[u8]) -> Vec<u8> {
        event(delta, 0x06, name)
    }

    fn rates(map: &TempoMap) -> Vec<(u64, f64)> {
        map.points()
            .iter()
            .map(|point| (point.pulse(), point.rate().bpm()))
            .collect()
    }

    /// 1920 ticks, one 4/4 bar at 480 PPQ.
    const BAR: &[u8] = &[0x8f, 0];

    #[test]
    fn tempo_map_smf_merges_global_events_of_all_tracks() {
        let tracks = [
            [
                tempo(&[0], 500_000),
                tempo(BAR, 666_667),
                tempo(BAR, 650_000),
            ]
            .concat(),
            [
                meter(&[0], 4, 2),
                meter(BAR, 6, 3),
                tempo(&[0], 666_667),
                marker(&[0], "후렴".as_bytes()),
                marker(&[0], "후렴".as_bytes()),
            ]
            .concat(),
        ];
        let data = file(480, &tracks);
        assert_eq!(data.summary().track_count, 0);
        assert_eq!(data.summary().ignored_meta, 0);
        let conductor = data.conductor().unwrap().unwrap();
        let map = conductor.tempo();
        // Whole tempos are restored; others keep the precision of the file.
        let exact = TempoRate::from_bpm(60_000_000. / 650_000.).unwrap().bpm();
        assert_eq!(rates(map), [(0, 120.), (3840, 90.), (7680, exact)]);
        assert_eq!(
            map.meters(),
            [
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(2, 6, 8).unwrap()
            ]
        );
        let markers: Vec<_> = conductor
            .markers()
            .items()
            .iter()
            .map(|marker| (marker.at(), marker.name()))
            .collect();
        assert_eq!(markers, [(3840, "후렴")]);
    }

    #[test]
    fn tempo_map_smf_starts_at_the_default_timing() {
        let data = file(480, &[tempo(&[0x83, 0x60], 1_000_000)]);
        let map = data.conductor().unwrap().unwrap().tempo();
        assert_eq!(rates(map), [(0, 120.), (960, 60.)]);
        assert_eq!(map.meters(), [MeterChange::new(1, 4, 4).unwrap()]);

        let note = vec![0, 0x90, 60, 90, 1, 60, 0];
        assert!(file(480, &[note]).conductor().unwrap().is_none());
    }

    #[test]
    fn tempo_map_review_smf_reports_unusable_timing_with_and_without_music() {
        use MidiFileError as E;
        // Ticks 10 and 11 at 9600 PPQ both round to pulse 1.
        type InvalidConductor = (u16, Vec<u8>, fn(&E) -> bool);
        let cases: [InvalidConductor; 7] = [
            (
                9600,
                [tempo(&[10], 500_000), tempo(&[1], 400_000)].concat(),
                |e| matches!(e, E::ConflictingTempo),
            ),
            (480, [meter(&[0], 3, 2), meter(&[0], 4, 2)].concat(), |e| {
                matches!(e, E::ConflictingTimeSignature)
            }),
            (
                480,
                [marker(&[0], b"a"), marker(&[0], b"b")].concat(),
                |e| matches!(e, E::ConflictingMarker),
            ),
            (480, meter(&[0x83, 0x60], 3, 2), |e| {
                matches!(e, E::TimeSignaturePosition)
            }),
            (480, meter(&[0], 4, 7), |e| {
                matches!(e, E::UnsupportedTimeSignature)
            }),
            (480, meter(&[0], 33, 2), |e| {
                matches!(e, E::UnsupportedTimeSignature)
            }),
            (480, marker(&[0], &[0xff, 0xfe]), |e| {
                matches!(e, E::MarkerName)
            }),
        ];
        for (ppq, events, expected) in cases {
            // Without music the file is refused for the same reason, not as an empty one.
            let alone = read_smf(&bytes(ppq, std::slice::from_ref(&events)));
            assert!(expected(&alone.unwrap_err()), "{events:?}");
            let note = vec![0, 0x90, 60, 90, 1, 60, 0];
            let data = file(ppq, &[events.clone(), note]);
            assert_eq!(data.summary().note_count, 1);
            assert!(expected(data.conductor().unwrap_err()), "{events:?}");
        }
    }
}
