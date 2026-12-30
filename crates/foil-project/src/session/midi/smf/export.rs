//! Writes the song's conductor and instrument tracks as a format 1 file.

use std::{
    collections::HashMap,
    io::{self, Write},
    ops::Range,
    sync::Arc,
};

use midly::{
    Format, Header, MetaMessage, MidiMessage, Smf, Timing, Track, TrackEvent, TrackEventKind,
    num::{u4, u7, u15, u24, u28},
};

use super::{MAX_SMF_BYTES, MICROS_PER_MINUTE, MidiFileError};
use crate::{
    session::{
        Material, Session,
        midi::{EventId, MidiPhrase, effective_velocity},
        timing::{MarkerBase, MarkerTrack},
    },
    time::{MIDI_PPQ, TICKS_PER_SECOND, TempoMap, TempoPoint, Transition},
};

/// The longest step that stands in for part of a tempo curve.
const STEP_PULSES: u64 = 60;
/// A file with more tempo events could not be read back into a tempo map.
const MAX_TEMPO_EVENTS: usize = 65_536;
/// A longer step is split when its timing strays further than this from the curve.
const STEP_ERROR_MICROS: f64 = 500.;

struct PulseEvent<'a> {
    pulse: u64,
    order: u8,
    id: EventId,
    kind: TrackEventKind<'a>,
    note_end: Option<u64>,
}

fn meta<'a>(message: MetaMessage<'a>) -> TrackEvent<'a> {
    TrackEvent {
        delta: u28::new(0),
        kind: TrackEventKind::Meta(message),
    }
}

fn delta(pulse: u64, previous: u64) -> Result<u28, MidiFileError> {
    u32::try_from(pulse - previous)
        .ok()
        .and_then(u28::try_from)
        .ok_or(MidiFileError::Delta)
}

fn midi(channel: u8, message: MidiMessage) -> TrackEventKind<'static> {
    TrackEventKind::Midi {
        channel: u4::new(channel),
        message,
    }
}

fn music_track<'a>(
    name: &'a str,
    mut events: Vec<PulseEvent<'a>>,
    end: u64,
) -> Result<Track<'a>, MidiFileError> {
    events.sort_unstable_by_key(|event| (event.pulse, event.order, event.id));
    let mut ends = HashMap::new();
    let mut track = Vec::with_capacity(events.len() + 2);
    track.push(meta(MetaMessage::TrackName(name.as_bytes())));
    let mut previous = 0;
    for PulseEvent {
        pulse,
        kind,
        note_end,
        ..
    } in events
    {
        if let (
            Some(stop),
            TrackEventKind::Midi {
                channel,
                message: MidiMessage::NoteOn { key, .. },
            },
        ) = (note_end, kind)
            && ends
                .insert((channel, key), stop)
                .is_some_and(|last| last > stop)
        {
            return Err(MidiFileError::NoteOrder {
                track: name.to_owned(),
                channel: channel.as_int() + 1,
                pitch: key.as_int(),
                pulse: stop,
            });
        }
        track.push(TrackEvent {
            delta: delta(pulse, previous)?,
            kind,
        });
        previous = pulse;
    }
    track.push(TrackEvent {
        delta: delta(end, previous)?,
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    Ok(track)
}

/// Whether the tempo moves between `point` and the point after it.
fn curves(point: TempoPoint, next: TempoPoint) -> bool {
    let end = match point.transition() {
        Transition::Hold => point.rate(),
        Transition::Ramp { end, .. } => end.unwrap_or(next.rate()),
        Transition::Section { end, .. } => end,
    };
    end != point.rate()
}

fn micros_per_quarter(micros: f64) -> Result<u24, MidiFileError> {
    u24::try_from(micros.round() as u32)
        .filter(|value| value.as_int() != 0)
        .ok_or(MidiFileError::Tempo)
}

fn push_tempo(events: &mut Vec<(u64, u24)>, pulse: u64, micros: u24) -> Result<(), MidiFileError> {
    if events.last().is_some_and(|&(_, last)| last == micros) {
        return Ok(());
    }
    if events.len() == MAX_TEMPO_EVENTS {
        return Err(MidiFileError::Timing);
    }
    events.push((pulse, micros));
    Ok(())
}

/// Tempo events in microseconds per quarter note. MIDI cannot ramp, so a curve becomes
/// short steps that each last as long as the part of the curve they replace.
fn tempo_events(map: &TempoMap) -> Result<Vec<(u64, u24)>, MidiFileError> {
    let micros_at = |pulse| {
        map.time_at_pulse(pulse)
            .map(|time| time.ticks() as f64 * 1e6 / TICKS_PER_SECOND as f64)
            .map_err(|_| MidiFileError::Timing)
    };
    let points = map.points();
    let mut events = Vec::new();
    // How far the steps written so far run ahead of the curves, from rounding.
    let mut error = 0.;
    for (index, &point) in points.iter().enumerate() {
        let Some(&next) = points.get(index + 1).filter(|&&next| curves(point, next)) else {
            let micros = f64::from(MICROS_PER_MINUTE) / point.rate().bpm();
            push_tempo(&mut events, point.pulse(), micros_per_quarter(micros)?)?;
            continue;
        };
        let (mut start, end) = (point.pulse(), next.pulse());
        if (end - start).div_ceil(STEP_PULSES) > (MAX_TEMPO_EVENTS - events.len()) as u64 {
            return Err(MidiFileError::Timing);
        }
        // The tempo is monotonic from one point to the next.
        let rising = match point.transition() {
            Transition::Ramp { end, .. } => end.unwrap_or(next.rate()).bpm(),
            Transition::Section { end, .. } => end.bpm(),
            Transition::Hold => unreachable!("varying segment"),
        } > point.rate().bpm();
        let mut start_time = micros_at(start)?;
        while start < end {
            let mut stop = end.min(start + STEP_PULSES);
            loop {
                let stop_time = micros_at(stop)?;
                let quarters = (stop - start) as f64 / MIDI_PPQ as f64;
                let micros = micros_per_quarter((stop_time - start_time - error) / quarters)?;
                let drift = |q: f64, time: f64| {
                    error + f64::from(micros.as_int()) * q - (time - start_time)
                };
                let end_error = drift(quarters, stop_time);
                let mut worst = error.abs().max(end_error.abs());
                // The extremum can fall between MIDI pulses, even in the smallest step.
                let tempo = f64::from(MICROS_PER_MINUTE) / f64::from(micros.as_int());
                let (mut low, mut high) = (0., quarters);
                for _ in 0..24 {
                    let mid = (low + high) * 0.5;
                    let time = map
                        .time_at(start as f64 / MIDI_PPQ as f64 + mid)
                        .map_err(|_| MidiFileError::Timing)?;
                    worst = worst.max(drift(mid, time.seconds() * 1e6).abs());
                    if (map.bpm_at(time) < tempo) == rising {
                        low = mid;
                    } else {
                        high = mid;
                    }
                }
                if stop - start == 1 && worst > 1_000. {
                    return Err(MidiFileError::Timing);
                }
                if stop - start == 1 || worst <= STEP_ERROR_MICROS {
                    push_tempo(&mut events, start, micros)?;
                    error = end_error;
                    start = stop;
                    start_time = stop_time;
                    break;
                }
                stop = start + (stop - start) / 2;
            }
        }
    }
    Ok(events)
}

/// The meter, tempo and marker events shared by every track. `markers` are in pulses.
fn conductor_track<'a>(
    map: &TempoMap,
    markers: &'a MarkerTrack,
) -> Result<Track<'a>, MidiFileError> {
    let mut events = Vec::new();
    for meter in map.meters() {
        events.push((
            map.bar_start(meter.bar())
                .map_err(|_| MidiFileError::Timing)?,
            0,
            MetaMessage::TimeSignature(
                meter.numerator(),
                meter.denominator().trailing_zeros() as u8,
                24,
                8,
            ),
        ));
    }
    events.extend(
        tempo_events(map)?
            .into_iter()
            .map(|(pulse, micros)| (pulse, 1, MetaMessage::Tempo(micros))),
    );
    events.extend(markers.items().iter().map(|marker| {
        (
            marker.at(),
            2,
            MetaMessage::Marker(marker.name().as_bytes()),
        )
    }));
    events.sort_by_key(|&(pulse, order, _)| (pulse, order));
    let mut track = Vec::with_capacity(events.len() + 1);
    let mut previous = 0;
    for (pulse, _, message) in events {
        track.push(TrackEvent {
            delta: delta(pulse, previous)?,
            kind: TrackEventKind::Meta(message),
        });
        previous = pulse;
    }
    track.push(meta(MetaMessage::EndOfTrack));
    Ok(track)
}

/// Writes format 1, with one conductor and an exported track per instrument. The caller
/// is responsible for writing to a temporary file before replacing an existing file.
pub fn write_smf(session: &Session, out: impl Write) -> Result<(), MidiFileError> {
    MidiExport::prepare(session)?.write(out)
}

/// An export pins only the active musical events, their effective velocity scale and the
/// song's tempo, meters and markers.
pub struct MidiExport {
    map: TempoMap,
    markers: MarkerTrack,
    tracks: Vec<ExportTrack>,
}

struct ExportTrack {
    name: Arc<str>,
    clips: Vec<ExportClip>,
}

struct ExportClip {
    range: Range<u64>,
    phrase: Arc<MidiPhrase>,
    percent: u16,
}

impl MidiExport {
    pub fn prepare(session: &Session) -> Result<Self, MidiFileError> {
        let mut clips = HashMap::<_, Vec<_>>::new();
        let mut has_music = false;
        for clip in session.clips() {
            let (Material::Midi(phrase), Some(range)) = (clip.material(), clip.pulse_range())
            else {
                continue;
            };
            has_music |= !phrase.notes().is_empty() || !phrase.cc().is_empty();
            clips.entry(clip.channel()).or_default().push(ExportClip {
                range,
                phrase: Arc::clone(phrase),
                percent: session.value(clip.param()).unwrap_or(100.).round() as u16,
            });
        }
        if !has_music {
            return Err(MidiFileError::Empty);
        }
        let tracks = session
            .channels()
            .iter()
            .filter(|channel| channel.is_instrument())
            .map(|channel| ExportTrack {
                name: channel.shared_name(),
                clips: clips.remove(&channel.id()).unwrap_or_default(),
            })
            .collect();
        let map = session.tempo().clone();
        let markers = session
            .markers()
            .with_base(MarkerBase::Musical, &map)
            .map_err(|_| MidiFileError::Timing)?;
        Ok(Self {
            map,
            markers,
            tracks,
        })
    }

    /// Whether the file will hold steps in place of tempo curves.
    pub fn has_tempo_curves(&self) -> bool {
        self.map
            .points()
            .windows(2)
            .any(|pair| curves(pair[0], pair[1]))
    }

    pub fn write(&self, out: impl Write) -> Result<(), MidiFileError> {
        let mut smf = Smf::new(Header::new(
            Format::Parallel,
            Timing::Metrical(u15::new(MIDI_PPQ as u16)),
        ));
        smf.tracks.push(conductor_track(&self.map, &self.markers)?);
        for track in &self.tracks {
            let mut events = Vec::new();
            let mut end = 0;
            for ExportClip {
                range,
                phrase,
                percent,
            } in &track.clips
            {
                end = end.max(range.end);
                for note in phrase.notes() {
                    let key = u7::new(note.pitch);
                    let start = range.start + note.start_pulse;
                    let stop = start + note.duration_pulses;
                    events.push(PulseEvent {
                        pulse: start,
                        order: 2,
                        id: note.id,
                        kind: midi(
                            note.channel,
                            MidiMessage::NoteOn {
                                key,
                                vel: u7::new(effective_velocity(note.velocity, *percent)),
                            },
                        ),
                        note_end: Some(stop),
                    });
                    events.push(PulseEvent {
                        pulse: stop,
                        order: 0,
                        id: note.id,
                        kind: midi(
                            note.channel,
                            MidiMessage::NoteOff {
                                key,
                                vel: u7::new(0),
                            },
                        ),
                        note_end: None,
                    });
                }
                for cc in phrase.cc() {
                    events.push(PulseEvent {
                        pulse: range.start + cc.pulse,
                        order: 1,
                        id: cc.id,
                        kind: midi(
                            cc.channel,
                            MidiMessage::Controller {
                                controller: u7::new(cc.controller),
                                value: u7::new(cc.value),
                            },
                        ),
                        note_end: None,
                    });
                }
            }
            smf.tracks.push(music_track(&track.name, events, end)?);
        }
        let mut limited = Limited {
            out,
            remaining: MAX_SMF_BYTES,
            exceeded: false,
        };
        let result = smf.write_std(&mut limited);
        if limited.exceeded {
            return Err(MidiFileError::TooLarge);
        }
        result.map_err(MidiFileError::from)
    }
}

struct Limited<W> {
    out: W,
    remaining: usize,
    exceeded: bool,
}

impl<W: Write> Write for Limited<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            self.exceeded = true;
            return Err(io::Error::other("MIDI file exceeds size limit"));
        }
        let written = self.out.write(bytes)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::TempoRate;

    fn ramp(from: f64, to: f64, bend: i8, pulses: u64) -> TempoMap {
        let rate = |bpm| TempoRate::from_bpm(bpm).unwrap();
        TempoMap::new(
            vec![
                TempoPoint::new(0, rate(from), Transition::Ramp { bend, end: None }),
                TempoPoint::new(pulses, rate(to), Transition::Hold),
            ],
            TempoMap::audio().meters().to_vec(),
        )
        .unwrap()
    }

    #[test]
    fn tempo_map_export_steps_stay_within_a_millisecond_of_extreme_ramps() {
        for (from, to) in [(4_f64, 65_535_f64), (65_535., 4.), (120., 60.), (60., 240.)] {
            for bend in [-100, 0, 100] {
                // At 65,535 BPM a single pulse spans only 27 ticks, fewer than
                // the 64 distinct knot times required by a bent ramp.
                let shortest = if bend != 0 && from.max(to) > 60_000. {
                    3
                } else {
                    1
                };
                for pulses in [shortest, shortest + 1, 61, 3840] {
                    let map = ramp(from, to, bend, pulses);
                    let events = match tempo_events(&map) {
                        Ok(events) => events,
                        Err(MidiFileError::Timing) if from == 4. || to == 4. => {
                            // A refusal needs an actual one-pulse interval that is too curved.
                            let at = |p: f64| map.time_at(p / MIDI_PPQ as f64).unwrap().seconds();
                            assert!((0..pulses).any(|p| {
                                let p = p as f64;
                                let left = at(p);
                                let length = at(p + 1.) - left;
                                (1..100).any(|i| {
                                    let f = f64::from(i) / 100.;
                                    (at(p + f) - left - f * length).abs() > 0.001
                                })
                            }));
                            continue;
                        }
                        Err(err) => panic!("{err}"),
                    };
                    let mut steps = events.iter().peekable();
                    let (mut micros, mut written) = (0, 0.);
                    for pulse in 0..=pulses {
                        if pulse > 0 {
                            written += f64::from(micros) / MIDI_PPQ as f64;
                        }
                        if let Some(&(_, next)) = steps.next_if(|&&(at, _)| at == pulse) {
                            micros = next.as_int();
                        }
                        let exact = map.time_at_pulse(pulse).unwrap().seconds() * 1e6;
                        assert!(
                            (written - exact).abs() <= 1_000.,
                            "{from}->{to} bend {bend} over {pulses} at {pulse}: {written} {exact}"
                        );
                    }
                    assert_eq!(steps.next(), None);
                }
            }
        }
    }

    #[test]
    fn tempo_map_export_refuses_tempos_and_curves_midi_cannot_hold() {
        assert!(matches!(
            tempo_events(&ramp(4., 20., 0, 1)),
            Err(MidiFileError::Timing)
        ));
        assert!(matches!(
            tempo_events(&ramp(120., 3., 0, 3840)),
            Err(MidiFileError::Tempo)
        ));
        let pulses = STEP_PULSES * MAX_TEMPO_EVENTS as u64 + 1;
        assert!(matches!(
            tempo_events(&ramp(120., 60., 0, pulses)),
            Err(MidiFileError::Timing)
        ));
    }
}
