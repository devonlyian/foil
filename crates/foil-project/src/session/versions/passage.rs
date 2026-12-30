//! Copies bars from another version into the working copy.
//!
//! Notes and automation keep their beats. Audio keeps the sound it had in its version, pinned to
//! that song's tempo map, so it can end before or after the bars it was placed on; fitted audio
//! follows the beats of the working copy instead.

use super::*;
use crate::{
    session::{
        automation::{self, AutomationPoint, Curve, Envelope},
        editing::{ClipClipboard, ClipEdit, Operation, Selection},
        timing::{
            AudioAnchor, AudioPlacement, AudioTempo, AudioWarp, BeatAnchor, FileTiming, PinnedWarp,
        },
    },
    time::{MIDI_PPQ, TICKS_PER_SECOND, TempoPoint, TempoRate, TimeError, Transition},
};

/// How far, in source ticks, a sampled beat grid may stray between two anchors: a frame at 48 kHz.
const GRID_TOLERANCE: f64 = (TICKS_PER_SECOND / 48_000) as f64;
/// The most anchors a [`FileTiming::Grid`] holds.
const MAX_ANCHORS: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PassageError {
    #[error("Choose at least one track and a range")]
    Empty,
    #[error("The track {0:?} is not available in both versions")]
    Track(ChannelId),
    #[error("The automation outside the range cannot be preserved exactly")]
    Automation(Param),
    #[error("The passage does not fit in the song")]
    Position,
}

/// Bars of another version, bound to one revision of the working copy.
#[derive(Debug, Clone)]
pub struct Passage {
    pub(super) origin: u64,
    pub(super) revision: u64,
    pub(super) source: RestoreSource,
    tracks: Vec<ChannelId>,
    pulses: Range<u64>,
    at: u64,
    automation: bool,
    fit_audio: bool,
}

/// Where a passage comes from and where it lands.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PassagePlacement {
    pub source: Range<Time>,
    /// The bars that are copied, in the source's pulses.
    pub source_pulses: Range<u64>,
    /// The bars that are replaced.
    pub target_pulses: Range<u64>,
    pub target: Range<Time>,
    /// Where audio that fills the source bars ends. Unless it is fitted to the beats it keeps
    /// its duration, so this may differ from the end of the bars.
    pub audio_end: Time,
}

impl Passage {
    /// Replaces the same number of beats from pulse `at` in the working copy.
    pub fn new(
        session: &Session,
        source: RestoreSource,
        tracks: Vec<ChannelId>,
        pulses: Range<u64>,
        at: u64,
    ) -> Self {
        Self {
            origin: session.origin,
            revision: session.revision,
            source,
            tracks,
            pulses,
            at,
            automation: false,
            fit_audio: false,
        }
    }

    /// Stretches audio onto the bars of the working copy instead of keeping its duration.
    #[must_use]
    pub const fn with_fit_audio(mut self, fit_audio: bool) -> Self {
        self.fit_audio = fit_audio;
        self
    }

    /// Also replaces volume, pan and plug-in automation in the range. [`Self::left_out`] names the
    /// curves that cannot come along.
    #[must_use]
    pub const fn with_automation(mut self, automation: bool) -> Self {
        self.automation = automation;
        self
    }

    pub fn placement(
        &self,
        source: &TempoMap,
        target: &TempoMap,
    ) -> Result<PassagePlacement, PassageError> {
        if self.pulses.is_empty() {
            return Err(PassageError::Empty);
        }
        let time = |tempo: &TempoMap, pulse| {
            tempo
                .time_at_pulse(pulse)
                .map_err(|_| PassageError::Position)
        };
        let end = self
            .at
            .checked_add(self.pulses.end - self.pulses.start)
            .ok_or(PassageError::Position)?;
        let from = time(source, self.pulses.start)?..time(source, self.pulses.end)?;
        let to = time(target, self.at)?..time(target, end)?;
        let audio_end = if self.fit_audio {
            to.end
        } else {
            to.start
                .checked_add(Time::from_ticks(from.end.ticks() - from.start.ticks()))
                .map_err(|_| PassageError::Position)?
        };
        Ok(PassagePlacement {
            source: from,
            source_pulses: self.pulses.clone(),
            target_pulses: self.at..end,
            target: to,
            audio_end,
        })
    }

    /// Plug-in curves of the source that the bars would leave behind.
    pub fn left_out(&self, source: &SongSnapshot, working: &Session) -> Vec<LeftOutCurve> {
        if !self.automation {
            return Vec::new();
        }
        self.tracks
            .iter()
            .flat_map(|&track| plugin_curves(source, working, track).1)
            .collect()
    }

    pub(super) fn bring(
        &self,
        source: &SongSnapshot,
        working: &SongSnapshot,
    ) -> Result<SongSnapshot, PassageError> {
        let placement = self.placement(source.tempo(), working.tempo())?;
        if self.tracks.is_empty() {
            return Err(PassageError::Empty);
        }
        let version = source.open();
        let mut draft = working.open();
        for &track in &self.tracks {
            let kind = |session: &Session| {
                session
                    .channel(track)
                    .filter(|channel| matches!(channel.id, ChannelId::Track(_)))
                    .map(Channel::is_instrument)
            };
            if kind(&version).is_none() || kind(&version) != kind(&draft) {
                return Err(PassageError::Track(track));
            }
            bring_clips(&version, &mut draft, track, &placement, self.fit_audio)?;
            if self.automation {
                for param in [Param::Gain(track), Param::Pan(track)] {
                    self.bring_automation(source, &mut draft, param)?;
                }
                for param in plugin_curves(source, &draft, track).0 {
                    self.bring_automation(source, &mut draft, param)?;
                }
            }
        }
        Ok(draft.song_snapshot())
    }

    fn bring_automation(
        &self,
        source: &SongSnapshot,
        draft: &mut Session,
        param: Param,
    ) -> Result<(), PassageError> {
        let failed = PassageError::Automation(param);
        let enabled = |envelope: Option<&Envelope>| envelope.is_some_and(Envelope::enabled);
        let (from, to) = (source.envelope(param), draft.envelope(param));
        if !enabled(from) && !enabled(to) {
            return Ok(());
        }
        // A curve that is switched off would be lost, not kept outside the range.
        if to.is_some() && !enabled(to) {
            return Err(failed);
        }
        let parameter = to.and_then(Envelope::parameter).cloned();
        let stepped = parameter
            .as_ref()
            .is_some_and(|parameter| parameter.stepped());
        let points = |envelope: Option<&Envelope>| {
            envelope
                .filter(|envelope| envelope.enabled())
                .map(|envelope| envelope.points().to_vec())
                .unwrap_or_default()
        };
        // A plug-in curve only gets here with points on both sides, so nothing plays its base.
        let base = |value: Option<f32>| match param {
            Param::Plugin { .. } => Some(0.),
            _ => value,
        };
        let (Some(from_base), Some(to_base)) =
            (base(source.value(param)), base(draft.value(param)))
        else {
            return Err(failed);
        };
        let mut from_points = points(from);
        if let (Some(old), Some(new)) = (from.and_then(Envelope::parameter), &parameter)
            && old != new
        {
            // The versions were drawn against different ranges of the same parameter.
            for point in &mut from_points {
                let value = new.normalized(old.plain(point.value()));
                *point = AutomationPoint::new(point.pulse(), value, point.interpolation());
            }
        }
        let to_points = points(to);
        let envelope = automation::splice(
            param,
            parameter,
            Curve {
                points: &to_points,
                base: to_base,
                stepped,
            },
            Curve {
                points: &from_points,
                base: from_base,
                stepped,
            },
            self.pulses.clone(),
            self.at,
            &draft.tempo,
        )
        .map_err(|_| failed)?;
        Arc::make_mut(&mut draft.mix)
            .envelopes
            .insert(param, envelope);
        Ok(())
    }
}

/// A plug-in curve that stays behind when bars are brought.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LeftOutCurve {
    pub track: ChannelId,
    pub device: Arc<str>,
    pub parameter: Arc<str>,
}

/// The plug-in curves of a track that can be spliced, and those that cannot because one version
/// has no plug-in or no curve to play. There the parameter keeps the plug-in's own value, which a
/// song does not know.
fn plugin_curves(
    source: &SongSnapshot,
    working: &Session,
    track: ChannelId,
) -> (Vec<Param>, Vec<LeftOutCurve>) {
    let (mut shared, mut left) = (Vec::new(), Vec::new());
    let from = source.channels().iter().find(|row| row.id == track);
    for device in from.into_iter().flat_map(Channel::plugins) {
        let addresses: BTreeSet<_> = source
            .device_curves(device)
            .chain(working.device_curves(device))
            .filter(|(_, envelope)| envelope.enabled())
            .map(|(address, _)| address)
            .collect();
        for address in addresses {
            let param = Param::Plugin { device, address };
            let curves = [source.envelope(param), working.envelope(param)];
            if curves[0].is_some_and(Envelope::enabled) && curves[1].is_some() {
                shared.push(param);
                continue;
            }
            let parameter = curves.into_iter().flatten().find_map(Envelope::parameter);
            left.push(LeftOutCurve {
                track,
                device: source
                    .device_name(DeviceId::Plugin(device))
                    .unwrap_or_default()
                    .into(),
                parameter: parameter.map_or("", |parameter| parameter.name()).into(),
            });
        }
    }
    (shared, left)
}

fn bring_clips(
    version: &Session,
    draft: &mut Session,
    track: ChannelId,
    placement: &PassagePlacement,
    fit_audio: bool,
) -> Result<(), PassageError> {
    let range = |time: &Range<Time>| Selection::Range {
        tracks: vec![track],
        time: time.clone(),
    };
    let edit = |draft: &mut Session, operation| {
        let edit = ClipEdit::new(draft, operation);
        match draft.execute(Command::EditClips(edit)) {
            Ok(()) | Err(EditError::EmptySelection) => Ok(()),
            Err(_) => Err(PassageError::Position),
        }
    };
    edit(draft, Operation::Delete(range(&placement.target)))?;
    let mut content = match version.copy_clips(&range(&placement.source)) {
        Ok(content) => content,
        Err(EditError::EmptySelection) => return Ok(()),
        Err(_) => return Err(PassageError::Position),
    };
    bring_recordings(version, draft, &mut content);
    content.adopt(draft);
    let mode = |session: &Session| session.channel(track).map(Channel::tempo_mode);
    let (Some(source_mode), Some(target_mode)) = (mode(version), mode(draft)) else {
        return Err(PassageError::Track(track));
    };
    let target = draft.tempo();
    content
        .repin_audio(|media, audio, warp| {
            let file = match source_mode {
                AudioTempo::Stretch => audio
                    .effective_timing(version.media(media).and_then(MediaSource::file_timing))
                    .cloned(),
                AudioTempo::Fixed | AudioTempo::Follow => None,
            };
            let heard = Heard {
                map: version.tempo(),
                file,
                warp,
            };
            let repinned = if fit_audio {
                let own = draft.media(media).and_then(MediaSource::file_timing);
                heard
                    .fit(audio, placement, target, target_mode, own)
                    .map(|(audio, ticks)| (audio, Some(ticks)))
            } else {
                heard.pin(audio).map(|audio| (audio, None))
            };
            repinned.map_err(|_| EditError::ClipBounds)
        })
        .map_err(|_| PassageError::Position)?;
    edit(
        draft,
        Operation::Paste {
            content: Arc::new(content),
            at: placement.target.start,
            track,
        },
    )
}

/// How a copied piece of audio sounded in its version.
struct Heard<'a> {
    map: &'a TempoMap,
    /// The file clock it was stretched by, if it was.
    file: Option<FileTiming>,
    warp: &'a AudioWarp,
}

impl Heard<'_> {
    /// Keeps the sound of the piece. Audio that was itself pasted is pinned already.
    fn pin(self, audio: &AudioPlacement) -> Result<AudioPlacement, TimeError> {
        if matches!(audio.anchor(), AudioAnchor::Pinned { .. }) {
            return Ok(audio.clone());
        }
        let start = self.warp.song_at(audio.source().start)?;
        let pinned = PinnedWarp::new(self.map.clone(), start, self.file, audio.speed_ppm())?;
        pinned_at(audio.source(), start, pinned)
    }

    /// Puts the beats the piece had in its version onto the same beats of the bars in `target`.
    /// Also returns the piece's new distance from the start of the passage. `own` is the tempo the
    /// working copy sets for the whole file.
    fn fit(
        self,
        audio: &AudioPlacement,
        placement: &PassagePlacement,
        target: &TempoMap,
        mode: AudioTempo,
        own: Option<&FileTiming>,
    ) -> Result<(AudioPlacement, u64), TimeError> {
        let source = audio.source();
        let heard_at = self.warp.song_at(source.start)?;
        let quarter = self.map.beat_at(heard_at)
            + (placement.target_pulses.start as f64 - placement.source_pulses.start as f64)
                / MIDI_PPQ as f64;
        let start = target.time_at(quarter)?;
        let offset = start
            .ticks()
            .checked_sub(placement.target.start.ticks())
            .ok_or(TimeError::Overflow)?;

        // The clock that carries the piece's beats in its version, and the speed that goes with
        // it. A pasted piece has the beats it is heard on there, not those of the song it first
        // came from.
        let (clock, speed_ppm) = match (audio.anchor(), &self.file) {
            (AudioAnchor::Pinned { warp, .. }, _)
                if warp.file().is_some() && !self.warp.is_identity() =>
            {
                (self.beat_grid(source.clone())?, 1_000_000)
            }
            (AudioAnchor::Time(_) | AudioAnchor::Quarter(_), Some(file)) => {
                (file.clone(), audio.speed_ppm())
            }
            // Natural playback: the file's beats are those of the song it plays in.
            (anchor, _) => {
                let mut speed = f64::from(audio.speed_ppm()) / 1_000_000.;
                if let AudioAnchor::Pinned { warp, .. } = anchor {
                    speed *= f64::from(warp.speed_ppm()) / 1_000_000.;
                }
                let song_start = Time::from_ticks((heard_at.ticks() as f64 * speed).round() as u64);
                let clock = FileTiming::Recorded {
                    map: at_speed(self.map, speed)?,
                    song_start,
                    source_start: source.start,
                };
                (clock, 1_000_000)
            }
        };
        // A file tempo would replace the clock of a placement that follows the song, so only a
        // pinned one can carry other beats then.
        let fitted = if mode == AudioTempo::Stretch && own.is_none_or(|own| *own == clock) {
            let anchor = AudioAnchor::quarter_at(target, start)?;
            AudioPlacement::new(source, anchor, Some(clock), speed_ppm)?
        } else {
            let pinned = PinnedWarp::new(target.clone(), start, Some(clock), speed_ppm)?;
            pinned_at(source, start, pinned)?
        };
        Ok((fitted, offset))
    }

    /// The beats `source` is heard on in this song, for audio whose own clock no longer runs
    /// evenly here because it was pasted with the clock of yet another song.
    fn beat_grid(&self, source: Range<Time>) -> Result<FileTiming, TimeError> {
        let first = self.warp.song_at(source.start)?;
        let last = self.warp.song_at(source.end)?;
        let origin = self.map.beat_at(first);
        let pulses = |quarter: f64| (quarter - origin) * MIDI_PPQ as f64;
        // The last anchor stays at least half a pulse inside the source, which may end with its
        // file; the grid's final interval carries on over the rest.
        let length = pulses(self.map.beat_at(last));
        let end = (length - 0.5).floor() as u64;
        if end == 0 {
            // Too short for two anchors.
            let seconds = source.end.seconds() - source.start.seconds();
            let bpm = 60. * length / MIDI_PPQ as f64 / seconds;
            return Ok(FileTiming::Constant(TempoRate::from_bpm(bpm)?));
        }
        let position = |pulse: u64| -> Result<Time, TimeError> {
            let time = self.map.time_at(origin + pulse as f64 / MIDI_PPQ as f64)?;
            self.warp.source_at(time)
        };

        // The motion changes its law where this song, the pinned one or the file does.
        let mut quarters: Vec<_> = self
            .map
            .linear_segments()
            .map(|(quarter, ..)| quarter)
            .collect();
        let mut at = first.seconds();
        while let Some(next) = self
            .warp
            .next_boundary(at)
            .filter(|&next| next < last.seconds())
        {
            let ticks = (next * TICKS_PER_SECOND as f64).round() as u64;
            quarters.push(self.map.beat_at(Time::from_ticks(ticks)));
            at = next;
        }
        let mut stops: Vec<_> = quarters
            .into_iter()
            .map(|quarter| pulses(quarter).round())
            .filter(|&pulse| pulse >= 1. && pulse < end as f64)
            .map(|pulse| pulse as u64)
            .chain([end])
            .collect();
        stops.sort_unstable();
        stops.dedup();

        // Halve every stretch between two stops until a straight line follows the sound.
        let mut anchors = vec![BeatAnchor::new(source.start, 0)];
        let (mut pulse, mut heard) = (0, source.start);
        let mut pending = Vec::new();
        for stop in stops {
            pending.push((stop, position(stop)?));
            while let Some(&(next, to)) = pending.last() {
                let middle = pulse + (next - pulse) / 2;
                if middle > pulse {
                    let actual = position(middle)?;
                    let share = (middle - pulse) as f64 / (next - pulse) as f64;
                    let [from, until] = [heard, to].map(|time| time.ticks() as f64);
                    if (actual.ticks() as f64 - from - share * (until - from)).abs()
                        > GRID_TOLERANCE
                    {
                        pending.push((middle, actual));
                        continue;
                    }
                }
                if anchors.len() == MAX_ANCHORS {
                    return Err(TimeError::MapLimit);
                }
                pending.pop();
                anchors.push(BeatAnchor::new(to, next));
                (pulse, heard) = (next, to);
            }
        }
        Ok(FileTiming::Grid(anchors.into()))
    }
}

fn pinned_at(
    source: Range<Time>,
    start: Time,
    warp: PinnedWarp,
) -> Result<AudioPlacement, TimeError> {
    let anchor = AudioAnchor::Pinned {
        start,
        warp: Arc::new(warp),
    };
    AudioPlacement::new(source, anchor, None, 1_000_000)
}

/// `map` with every time multiplied by `speed`.
fn at_speed(map: &TempoMap, speed: f64) -> Result<TempoMap, TimeError> {
    if speed == 1. {
        return Ok(map.clone());
    }
    let rate = |rate: TempoRate| TempoRate::from_bpm(rate.bpm() / speed);
    let points = map
        .points()
        .iter()
        .map(|point| {
            let transition = match point.transition() {
                Transition::Hold => Transition::Hold,
                Transition::Ramp { bend, end } => Transition::Ramp {
                    bend,
                    end: end.map(rate).transpose()?,
                },
                Transition::Section {
                    bend,
                    from_ppb,
                    to_ppb,
                    end,
                } => Transition::Section {
                    bend,
                    from_ppb,
                    to_ppb,
                    end: rate(end)?,
                },
            };
            Ok(TempoPoint::new(
                point.pulse(),
                rate(point.rate())?,
                transition,
            ))
        })
        .collect::<Result<_, TimeError>>()?;
    TempoMap::new(points, map.meters().to_vec())
}

/// Adds the media and takes that the copied clips play.
pub(super) fn bring_recordings(
    version: &Session,
    draft: &mut Session,
    content: &mut ClipClipboard,
) {
    let recordings: BTreeSet<_> = content.recordings().collect();
    for (media, take) in recordings {
        if let Some(source) = version.media(media)
            && let Err(ix) = draft.media.binary_search_by_key(&media, MediaSource::id)
        {
            Arc::make_mut(&mut draft.media).insert(ix, source.clone());
        }
        let Some(id) = take else { continue };
        let Err(ix) = draft.takes.binary_search_by_key(&id, Take::id) else {
            continue;
        };
        match version.take(id).filter(|take| {
            let track = take.track();
            // A frozen track has set its takes aside, perhaps this one too.
            !draft.is_frozen(track) && draft.channel(track).is_some_and(Channel::is_audio_track)
        }) {
            Some(take) => Arc::make_mut(&mut draft.takes).insert(ix, take.clone()),
            None => content.detach_take(id),
        }
    }
}

#[cfg(test)]
mod tests;
