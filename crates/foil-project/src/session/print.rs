//! Turning tracks into audio: what a freeze or bounce renders, from one fixed revision.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::{
    routing::{RouteKind, route_edges},
    versions::{BranchId, Counters, SongSnapshot},
    *,
};
use crate::time::TimeError;

mod edit;
mod frozen;

pub(super) use edit::copy_mix;
pub use edit::{PrintAction, PrintDelta, PrintEdit};
pub(super) use frozen::{FirstPrint, FrozenSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintKind {
    Freeze,
    BounceTracks,
    BounceSelection,
}

/// What to keep after the last clip, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tail {
    Off,
    /// Up to this much, while it is still heard.
    Auto(u32),
    Fixed(u32),
}

impl Tail {
    pub const SECONDS: [u32; 4] = [2, 5, 10, 30];

    /// The most it can keep.
    pub const fn seconds(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Auto(seconds) | Self::Fixed(seconds) => seconds,
        }
    }

    fn duration(self) -> Result<Time, EditError> {
        if self != Self::Off && !Self::SECONDS.contains(&self.seconds()) {
            return Err(EditError::Invalid);
        }
        Ok(Time::from_ticks(
            u64::from(self.seconds()) * TICKS_PER_SECOND,
        ))
    }
}

/// How much of the channel goes into the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintPoint {
    /// Only the clips, with their gain and fades.
    Events,
    /// The clips, the instrument and the inserts, ahead of the fader.
    Inserts,
    /// The same after the fader and pan.
    Fader,
}

/// One file to render.
#[derive(Debug, Clone)]
pub struct PrintPart {
    track: ChannelId,
    clips: Vec<ClipId>,
    span: Range<Time>,
    point: PrintPoint,
    channels: u16,
}

impl PrintPart {
    pub const fn track(&self) -> ChannelId {
        self.track
    }

    /// The clips to render, in time order.
    pub fn clips(&self) -> &[ClipId] {
        &self.clips
    }

    /// From the start of the first clip to the end of the last one.
    pub fn span(&self) -> Range<Time> {
        self.span.clone()
    }

    pub const fn point(&self) -> PrintPoint {
        self.point
    }

    /// One where the pan law still has to spread a mono signal, two otherwise.
    pub const fn channels(&self) -> u16 {
        self.channels
    }

    /// The project frames of the span.
    pub fn frames(&self, rate_hz: u32) -> Result<Range<u64>, TimeError> {
        Ok(self.span.start.frame_at(rate_hz)?..self.span.end.frame_at(rate_hz)?)
    }

    /// Silent frames, at most one, that the file needs at its end. Both ends of the span round to
    /// a frame on their own, so the frames between them can be shorter than its ticks.
    pub fn padding(&self, rate_hz: u32) -> Result<u64, TimeError> {
        let frames = self.frames(rate_hz)?;
        let frame_ticks = Time::from_frames(1, rate_hz)?.ticks();
        let ticks = self.span.end.ticks() - self.span.start.ticks();
        Ok(ticks
            .div_ceil(frame_ticks)
            .saturating_sub(frames.end - frames.start))
    }
}

/// The working copy a print was prepared from. Any change since makes the print stale.
#[derive(Debug, Clone)]
struct Base {
    origin: u64,
    revision: u64,
    project: Uuid,
    branch: BranchId,
    counters: Counters,
    song: SongSnapshot,
}

impl Base {
    fn read(session: &Session) -> Self {
        Self {
            origin: session.origin(),
            revision: session.revision(),
            project: session.versions().project_id(),
            branch: session.versions().active_branch(),
            counters: Counters::read(session),
            song: session.song_snapshot(),
        }
    }

    fn is_current(&self, session: &Session) -> bool {
        self.origin == session.origin()
            && self.revision == session.revision()
            && self.project == session.versions().project_id()
            && self.branch == session.versions().active_branch()
            && self.counters == Counters::read(session)
            && self.song.matches(session)
    }
}

/// The fixed input of one render: every file of a request, from one revision.
#[derive(Debug, Clone)]
pub struct PrintPlan {
    base: Base,
    kind: PrintKind,
    rate_hz: u32,
    tail: Tail,
    parts: Vec<PrintPart>,
}

impl PrintPlan {
    /// One file for each whole track, without its muted parts.
    pub fn tracks(
        session: &Session,
        kind: PrintKind,
        tracks: &[ChannelId],
        rate_hz: u32,
        tail: Tail,
    ) -> Result<Self, EditError> {
        if session.is_demo() {
            return Err(EditError::Unavailable);
        }
        if tracks.is_empty() {
            return Err(EditError::EmptySelection);
        }
        let tail_time = tail.duration()?;
        Time::from_frames(1, rate_hz).map_err(|_| EditError::Invalid)?;
        let chosen: HashSet<_> = tracks.iter().copied().collect();
        if chosen.len() != tracks.len()
            || tracks
                .iter()
                .any(|&id| !matches!(id, ChannelId::Track(_)) || session.channel(id).is_none())
        {
            return Err(EditError::Invalid);
        }
        match kind {
            PrintKind::Freeze => {
                if let Some(&track) = tracks.iter().find(|&&id| session.is_frozen(id)) {
                    return Err(EditError::FrozenTrack(track));
                }
            }
            PrintKind::BounceTracks => session.check_track_limit(tracks.len())?,
            PrintKind::BounceSelection => return Err(EditError::Invalid),
        }
        let mut clips = BTreeMap::<_, Vec<_>>::new();
        for clip in session.clips() {
            if chosen.contains(&clip.channel) && !clip.muted {
                clips.entry(clip.channel).or_default().push(clip);
            }
        }
        let mut parts = Vec::with_capacity(tracks.len());
        for channel in session.channels() {
            if !chosen.contains(&channel.id) {
                continue;
            }
            let clips = clips.remove(&channel.id).ok_or(EditError::EmptySelection)?;
            let part = PrintPart::new(session, channel, clips, PrintPoint::Inserts)?;
            part.span
                .end
                .checked_add(tail_time)
                .map_err(|_| EditError::ClipBounds)?;
            parts.push(part);
        }
        Ok(Self {
            base: Base::read(session),
            kind,
            rate_hz,
            tail,
            parts,
        })
    }

    /// One file for the chosen clips of each audio track, and one for each chosen MIDI part.
    pub fn selection(session: &Session, clips: &[ClipId], rate_hz: u32) -> Result<Self, EditError> {
        if session.is_demo() {
            return Err(EditError::Unavailable);
        }
        if clips.is_empty() {
            return Err(EditError::EmptySelection);
        }
        Time::from_frames(1, rate_hz).map_err(|_| EditError::Invalid)?;
        let chosen: HashSet<_> = clips.iter().copied().collect();
        if chosen.len() != clips.len() || clips.iter().any(|&id| session.clip(id).is_none()) {
            return Err(EditError::Invalid);
        }
        let mut parts = Vec::new();
        let mut instruments = 0;
        for channel in session.channels() {
            let clips = session
                .clips
                .iter()
                .filter(|clip| clip.channel == channel.id && chosen.contains(&clip.id));
            let mut clips: Vec<_> = clips.collect();
            if clips.is_empty() {
                continue;
            }
            if channel.is_audio_track() {
                let part = PrintPart::new(session, channel, clips, PrintPoint::Events)?;
                session.check_print_events(&part, &chosen)?;
                parts.push(part);
                continue;
            }
            if clips.iter().any(|clip| clip.muted) {
                return Err(EditError::MutedPart(channel.id));
            }
            session.check_print_parts(channel)?;
            instruments += 1;
            clips.sort_unstable_by_key(|clip| (clip.time_range().map(|time| time.start), clip.id));
            for clip in clips {
                parts.push(PrintPart::new(
                    session,
                    channel,
                    vec![clip],
                    PrintPoint::Fader,
                )?);
            }
        }
        session.check_track_limit(instruments)?;
        Ok(Self {
            base: Base::read(session),
            kind: PrintKind::BounceSelection,
            rate_hz,
            tail: Tail::Off,
            parts,
        })
    }

    pub const fn kind(&self) -> PrintKind {
        self.kind
    }

    pub const fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    pub const fn tail(&self) -> Tail {
        self.tail
    }

    pub const fn song(&self) -> &SongSnapshot {
        &self.base.song
    }

    /// In the order of the tracks, then in time order.
    pub fn parts(&self) -> &[PrintPart] {
        &self.parts
    }

    /// Whether the working copy is still the one this was prepared from.
    pub fn is_current(&self, session: &Session) -> bool {
        self.base.is_current(session)
    }
}

impl PrintPart {
    fn new(
        session: &Session,
        channel: &Channel,
        mut clips: Vec<&Arc<Clip>>,
        point: PrintPoint,
    ) -> Result<Self, EditError> {
        clips.sort_unstable_by_key(|clip| (clip.time_range().map(|time| time.start), clip.id));
        let times = || clips.iter().filter_map(|clip| clip.time_range());
        let start = times().map(|time| time.start).min();
        let end = times().map(|time| time.end).max();
        let (Some(start), Some(end)) = (start, end) else {
            return Err(EditError::EmptySelection);
        };
        if start >= end {
            return Err(EditError::ClipBounds);
        }
        Ok(Self {
            track: channel.id,
            channels: print_channels(session, channel, &clips, point)?,
            clips: clips.iter().map(|clip| clip.id).collect(),
            span: start..end,
            point,
        })
    }
}

/// How many channels a file needs so that the fader still treats it like the live signal.
fn print_channels(
    session: &Session,
    channel: &Channel,
    clips: &[&Arc<Clip>],
    point: PrintPoint,
) -> Result<u16, EditError> {
    if point == PrintPoint::Fader {
        return Ok(2);
    }
    // Clips alone still go through the inserts, so only their own channels count.
    let processed = point == PrintPoint::Inserts
        && channel
            .inserts()
            .iter()
            .any(|&device| !session.bypassed(channel.id, device));
    if processed || channel.instrument_device().is_some() {
        return Ok(2);
    }
    let mut channels = None;
    for clip in clips {
        let own = match clip.material() {
            Material::Wav(media) => session
                .media(*media)
                .ok_or(EditError::Invalid)?
                .fingerprint()
                .channels(),
            // The built-in piano is mono.
            _ => 1,
        };
        // The pan law of a mono clip differs from that of a stereo one, so one file cannot hold
        // both ahead of the fader.
        if *channels.get_or_insert(own) != own {
            return Err(EditError::MixedPrintChannels(channel.id));
        }
    }
    channels.ok_or(EditError::EmptySelection)
}

impl Session {
    /// One file replaces everything between the first and the last chosen clip.
    fn check_print_events(
        &self,
        part: &PrintPart,
        chosen: &HashSet<ClipId>,
    ) -> Result<(), EditError> {
        let between = self.clips.iter().any(|clip| {
            clip.channel == part.track
                && !chosen.contains(&clip.id)
                && clip
                    .time_range()
                    .is_some_and(|time| time.start < part.span.end && part.span.start < time.end)
        });
        let torn = self
            .crossfades
            .iter()
            .any(|fade| part.clips.contains(&fade.left) != part.clips.contains(&fade.right));
        if between || torn {
            return Err(EditError::SplitPrintSelection(part.track));
        }
        Ok(())
    }

    /// The bounced parts leave from after the fader of `channel`, on another track. What took the
    /// signal earlier, or listens to the channel itself, would lose them.
    fn check_print_parts(&self, channel: &Channel) -> Result<(), EditError> {
        let id = channel.id;
        if let Some(owner) = self.mix.frozen_listener(id) {
            return Err(EditError::PrintDependency(owner));
        }
        let early = channel.sends().iter().any(|&(target, _)| {
            self.send_mode(id, target)
                .is_some_and(|mode| mode.enabled && mode.pre_fader)
        });
        if early
            || self
                .mix
                .units
                .values()
                .any(|unit| unit.sidechain() == Some(id))
        {
            return Err(EditError::PrintSends(id));
        }
        Ok(())
    }

    /// The track and every channel its active inserts listen to, directly or through others. What
    /// the track plays into is not among them.
    pub fn print_dependencies(&self, track: ChannelId) -> BTreeSet<ChannelId> {
        let edges: Vec<_> = route_edges(&self.channels, &self.mix.units)
            .filter(|edge| match edge.kind {
                RouteKind::Output => true,
                RouteKind::Send => self
                    .send_mode(edge.from, edge.to)
                    .is_none_or(|mode| mode.enabled),
                RouteKind::Sidechain(device) => !self.bypassed(edge.to, device),
            })
            .filter(|edge| self.channel(edge.from).is_some())
            .collect();
        let mut found = BTreeSet::from([track]);
        let mut pending = vec![track];
        while let Some(to) = pending.pop() {
            for edge in edges.iter().filter(|edge| edge.to == to) {
                if found.insert(edge.from) {
                    pending.push(edge.from);
                }
            }
        }
        found
    }
}

#[cfg(test)]
pub(super) mod tests;
