//! Standard MIDI Files at the project pulse boundary: notes and CCs become track edits, and
//! global events the conductor.

use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{self, Read},
    path::Path,
    sync::Arc,
};

use midly::{
    EventBytemapIter, Format, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind,
};
use thiserror::Error;

use super::{CcInput, MidiClipInput, MidiOp, NoteInput};
use crate::{session::MAX_SOURCE_TRACKS, time::MIDI_PPQ};

mod conductor;
pub use conductor::Conductor;
use conductor::Globals;

pub const MAX_SMF_BYTES: usize = 64 * 1024 * 1024;
const MICROS_PER_MINUTE: u32 = 60_000_000;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum MidiFileError {
    #[error("Choose a .mid or .midi file")]
    Extension,
    #[error("The MIDI file exceeds 64 MiB")]
    TooLarge,
    #[error("Only Standard MIDI File formats 0 and 1 are supported")]
    Format,
    #[error("Only positive metrical MIDI timing (PPQ) is supported")]
    Division,
    #[error("Invalid or incomplete MIDI file")]
    Malformed,
    #[error("Invalid or incomplete MIDI file: {0}")]
    Parse(#[from] midly::Error),
    #[error("Too many MIDI tracks (maximum {MAX_SOURCE_TRACKS} music tracks)")]
    Tracks,
    #[error("No MIDI notes or controller events")]
    Empty,
    #[error("A MIDI event is too far from the previous event for a Standard MIDI File")]
    Delta,
    #[error("Tempo cannot be represented in a Standard MIDI File or Foil project")]
    Tempo,
    #[error("MIDI export cannot hold this many tempo changes, or markers this close together")]
    Timing,
    #[error("The file has different tempos at the same position")]
    ConflictingTempo,
    #[error("The file has different time signatures at the same position")]
    ConflictingTimeSignature,
    #[error("The file has different markers at the same position")]
    ConflictingMarker,
    #[error("The file changes the time signature in the middle of a bar")]
    TimeSignaturePosition,
    #[error("The file uses a time signature that Foil does not support")]
    UnsupportedTimeSignature,
    #[error("A marker name is empty, too long or not UTF-8 text")]
    MarkerName,
    #[error("The file has too many tempo, time signature or marker events")]
    TimingLimit,
    #[error(
        "Overlapping notes end out of order on {track}, MIDI channel {channel}, pitch {pitch}, at pulse {pulse}. Shorten or move one note and try again."
    )]
    NoteOrder {
        track: String,
        channel: u8,
        pitch: u8,
        pulse: u64,
    },
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// What the file holds, for review before an import.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct MidiImportSummary {
    pub track_count: usize,
    pub note_count: usize,
    pub cc_count: usize,
    pub first_bpm: Option<u32>,
    /// A single nonzero-position tempo also loses its original placement.
    pub varying_tempo: bool,
    /// First time signature's numerator and denominator exponent (2^n).
    pub first_meter: Option<(u8, u8)>,
    pub varying_meter: bool,
    pub ignored_meta: usize,
    pub ignored_program: usize,
    pub ignored_pitch_bend: usize,
    pub ignored_sysex: usize,
    pub ignored_other: usize,
    pub unmatched_off: usize,
    pub unclosed_on: usize,
}

#[derive(Debug)]
pub struct MidiImport {
    tracks: Vec<ImportTrack>,
    summary: MidiImportSummary,
    conductor: Result<Option<Conductor>, MidiFileError>,
}

impl MidiImport {
    pub fn summary(&self) -> &MidiImportSummary {
        &self.summary
    }

    /// The timing of the file, `None` when it states none, or why it cannot be applied.
    /// Its pulse 0 is the start of the song, wherever the tracks are placed.
    pub fn conductor(&self) -> Result<Option<&Conductor>, &MidiFileError> {
        self.conductor.as_ref().map(Option::as_ref)
    }

    /// Adds one track/clip per musical track. The caller controls placement and whether to
    /// apply the conductor, and executes all operations together as one project command.
    pub fn append_tracks(self, start_pulse: u64, file_stem: &str, ops: &mut Vec<MidiOp>) {
        for track in self.tracks {
            let name = track.name.as_deref().unwrap_or(file_stem);
            let name: Arc<str> = match track.split_channel {
                Some(channel) => format!("{name} · {}", channel + 1).into(),
                None => name.into(),
            };
            let clip = MidiClipInput::new(
                Arc::clone(&name),
                start_pulse,
                track.length_pulses,
                track.notes,
                track.cc,
            );
            ops.push(MidiOp::AddTrack {
                name,
                clips: vec![clip],
            });
        }
    }
}

pub fn is_midi_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mid") || ext.eq_ignore_ascii_case("midi"))
}

/// Reads at most one byte beyond the limit, even if the file grows while it is open.
pub fn read_smf_file(path: &Path) -> Result<MidiImport, MidiFileError> {
    if !is_midi_path(path) {
        return Err(MidiFileError::Extension);
    }
    if !path.metadata()?.is_file() {
        return Err(MidiFileError::Malformed);
    }
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_SMF_BYTES as u64 {
        return Err(MidiFileError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_SMF_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    read_smf(&bytes)
}

#[derive(Debug, Default)]
struct ImportTrack {
    name: Option<Arc<str>>,
    split_channel: Option<u8>,
    length_pulses: u64,
    notes: Vec<NoteInput>,
    cc: Vec<CcInput>,
    held: HashMap<(u8, u8), VecDeque<usize>>,
}

impl ImportTrack {
    fn on(&mut self, channel: u8, pitch: u8, pulse: u64, velocity: u8) {
        self.held
            .entry((channel, pitch))
            .or_default()
            .push_back(self.notes.len());
        self.notes
            .push(NoteInput::new(channel, pitch, pulse, 0, velocity));
    }

    fn off(&mut self, channel: u8, pitch: u8, pulse: u64) -> bool {
        let key = (channel, pitch);
        let Some(queue) = self.held.get_mut(&key) else {
            return false;
        };
        let Some(ix) = queue.pop_front() else {
            return false;
        };
        if queue.is_empty() {
            self.held.remove(&key);
        }
        self.close(ix, pulse);
        true
    }

    fn close(&mut self, ix: usize, pulse: u64) {
        let note = &mut self.notes[ix];
        note.duration_pulses = (pulse - note.start_pulse).max(1);
    }

    fn finish(
        mut self,
        end: u64,
        name: Option<Arc<str>>,
        summary: &mut MidiImportSummary,
    ) -> Option<Self> {
        if self.notes.is_empty() && self.cc.is_empty() {
            return None;
        }
        for ix in std::mem::take(&mut self.held).into_values().flatten() {
            self.close(ix, end);
            summary.unclosed_on += 1;
        }
        // Pulse conversion can also coalesce different ticks. Keep the last file value,
        // and keep the order of distinct controllers at that pulse.
        let mut previous = None;
        let mut seen = [0u128; 16];
        self.cc.reverse();
        self.cc.retain(|point| {
            if previous != Some(point.pulse) {
                previous = Some(point.pulse);
                seen.fill(0);
            }
            let channel = &mut seen[usize::from(point.channel)];
            let mask = 1u128 << point.controller;
            let keep = *channel & mask == 0;
            *channel |= mask;
            keep
        });
        self.cc.reverse();
        self.length_pulses = end.max(self.cc.last().map_or(0, |cc| cc.pulse + 1)).max(
            self.notes
                .iter()
                .map(|note| note.start_pulse + note.duration_pulses)
                .max()
                .unwrap_or(0),
        );
        self.name = name;
        summary.track_count += 1;
        summary.note_count += self.notes.len();
        summary.cc_count += self.cc.len();
        Some(self)
    }
}

/// Whether sorted events change the value, or first state it after the start.
fn varying<T: PartialEq>(events: &[(u64, T)]) -> bool {
    events
        .first()
        .is_some_and(|(tick, first)| *tick != 0 || events.iter().any(|(_, value)| value != first))
}

fn read_chunk<'a>(bytes: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8]), MidiFileError> {
    let (header, rest) = bytes.split_at_checked(8).ok_or(MidiFileError::Malformed)?;
    let len = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let (body, rest) = rest.split_at_checked(len).ok_or(MidiFileError::Malformed)?;
    *bytes = rest;
    Ok((&header[..4], body))
}

fn ends_at_eot(body: &[u8]) -> bool {
    const EOT: &[u8] = &[0xff, 0x2f, 0];
    let Some(prefix) = body.strip_suffix(EOT) else {
        return false;
    };
    // Midly accepts nonempty EOT payloads. If there is another possible EOT before
    // the suffix, check the actual event bytes so a payload cannot spoof the suffix.
    !prefix.windows(2).any(|bytes| bytes == &EOT[..2])
        || matches!(
            EventBytemapIter::new(body).last(),
            Some(Ok((
                EOT,
                TrackEvent {
                    kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
                    ..
                }
            )))
        )
}

fn check_chunks(mut bytes: &[u8]) -> Result<(), MidiFileError> {
    let (tag, header) = read_chunk(&mut bytes)?;
    let [hi, lo, tracks_hi, tracks_lo, _, _, ..] = *header else {
        return Err(MidiFileError::Malformed);
    };
    if tag != b"MThd" {
        return Err(MidiFileError::Malformed);
    }
    let format = u16::from_be_bytes([hi, lo]);
    if format > 1 {
        return Err(MidiFileError::Format);
    }
    let count = usize::from(u16::from_be_bytes([tracks_hi, tracks_lo]));
    if count == 0 || (format == 0 && count != 1) {
        return Err(MidiFileError::Malformed);
    }
    // Format 1 can fit the maximum number of music tracks and one conductor.
    if count > MAX_SOURCE_TRACKS + 1 {
        return Err(MidiFileError::Tracks);
    }
    let mut actual = 0;
    while !bytes.is_empty() {
        let (tag, body) = read_chunk(&mut bytes)?;
        if tag == b"MThd" {
            return Err(MidiFileError::Malformed);
        }
        // Standard MIDI Files may contain unknown extension chunks.
        if tag == b"MTrk" {
            if !ends_at_eot(body) {
                return Err(MidiFileError::Malformed);
            }
            actual += 1;
            if actual > count {
                return Err(MidiFileError::Malformed);
            }
        }
    }
    if actual != count {
        return Err(MidiFileError::Malformed);
    }
    Ok(())
}

/// Decodes SMF 0/1. Each absolute timestamp is rounded once to 960 PPQ.
pub fn read_smf(bytes: &[u8]) -> Result<MidiImport, MidiFileError> {
    if bytes.len() > MAX_SMF_BYTES {
        return Err(MidiFileError::TooLarge);
    }
    check_chunks(bytes)?;
    let smf = Smf::parse(bytes)?;
    let Timing::Metrical(ppq) = smf.header.timing else {
        return Err(MidiFileError::Division);
    };
    let ppq = u128::from(ppq.as_int());
    if ppq == 0 {
        return Err(MidiFileError::Division);
    }
    let to_pulse = |tick: u64| {
        let pulse = (u128::from(tick) * u128::from(MIDI_PPQ) + ppq / 2) / ppq;
        // Reserve one pulse to extend a coincident off or a CC at EOT.
        u64::try_from(pulse + 1)
            .map(|p| p - 1)
            .map_err(|_| MidiFileError::Delta)
    };
    let split = smf.header.format == Format::SingleTrack;
    let mut import = MidiImport {
        tracks: Vec::new(),
        summary: MidiImportSummary::default(),
        conductor: Ok(None),
    };
    let mut globals = Globals::default();
    for events in smf.tracks {
        let mut tracks = (0..if split { 16 } else { 1 })
            .map(|channel| ImportTrack {
                split_channel: split.then_some(channel),
                ..ImportTrack::default()
            })
            .collect::<Vec<_>>();
        let mut tick = 0u64;
        let mut name = None;
        if !matches!(
            events.last().map(|event| event.kind),
            Some(TrackEventKind::Meta(MetaMessage::EndOfTrack))
        ) {
            return Err(MidiFileError::Malformed);
        }
        let end_ix = events.len() - 1;
        for (ix, event) in events.into_iter().enumerate() {
            tick = tick
                .checked_add(u64::from(event.delta.as_int()))
                .ok_or(MidiFileError::Delta)?;
            match event.kind {
                TrackEventKind::Midi { channel, message } => {
                    let channel = channel.as_int();
                    let track = &mut tracks[if split { usize::from(channel) } else { 0 }];
                    match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() != 0 => {
                            track.on(channel, key.as_int(), to_pulse(tick)?, vel.as_int());
                        }
                        MidiMessage::NoteOff { key, .. } | MidiMessage::NoteOn { key, .. } => {
                            if !track.off(channel, key.as_int(), to_pulse(tick)?) {
                                import.summary.unmatched_off += 1;
                            }
                        }
                        MidiMessage::Controller { controller, value } => {
                            track.cc.push(CcInput::new(
                                channel,
                                controller.as_int(),
                                to_pulse(tick)?,
                                value.as_int(),
                            ))
                        }
                        MidiMessage::ProgramChange { .. } => import.summary.ignored_program += 1,
                        MidiMessage::PitchBend { .. } => import.summary.ignored_pitch_bend += 1,
                        _ => import.summary.ignored_other += 1,
                    }
                }
                TrackEventKind::Meta(meta) => match meta {
                    MetaMessage::EndOfTrack if ix == end_ix => {}
                    MetaMessage::EndOfTrack => return Err(MidiFileError::Malformed),
                    MetaMessage::Tempo(value) if value.as_int() != 0 => {
                        globals.tempos.push((tick, value.as_int()))
                    }
                    MetaMessage::Tempo(_) => return Err(MidiFileError::Tempo),
                    MetaMessage::TimeSignature(numerator, exponent, ..) if numerator != 0 => {
                        globals.meters.push((tick, (numerator, exponent)))
                    }
                    MetaMessage::Marker(text) => globals.markers.push((tick, text)),
                    MetaMessage::TimeSignature(..) | MetaMessage::Unknown(0x51 | 0x58, _) => {
                        return Err(MidiFileError::Malformed);
                    }
                    MetaMessage::TrackName(text) if name.is_none() => {
                        let clean = String::from_utf8_lossy(text).replace(char::is_control, " ");
                        let clean = clean.trim();
                        if !clean.is_empty() {
                            name = Some(Arc::from(clean));
                        }
                    }
                    _ => import.summary.ignored_meta += 1,
                },
                TrackEventKind::SysEx(_) | TrackEventKind::Escape(_) => {
                    import.summary.ignored_sysex += 1
                }
            }
        }
        let end = to_pulse(tick)?;
        for track in tracks {
            if let Some(track) = track.finish(end, name.clone(), &mut import.summary) {
                if import.tracks.len() == MAX_SOURCE_TRACKS {
                    return Err(MidiFileError::Tracks);
                }
                import.tracks.push(track);
            }
        }
    }
    globals.sort();
    import.conductor = match globals.conductor(to_pulse) {
        // Without music the timing is all the file has, so say why it can't be used.
        Ok(None) if import.tracks.is_empty() => return Err(MidiFileError::Empty),
        Err(error) if import.tracks.is_empty() => return Err(error),
        conductor => conductor,
    };
    import.summary.first_bpm = globals
        .tempos
        .first()
        .map(|&(_, micros)| (MICROS_PER_MINUTE + micros / 2) / micros);
    import.summary.varying_tempo = varying(&globals.tempos);
    import.summary.first_meter = globals.meters.first().map(|&(_, meter)| meter);
    import.summary.varying_meter = varying(&globals.meters);
    Ok(import)
}

mod export;
pub use export::{MidiExport, write_smf};

#[cfg(test)]
mod tests;
