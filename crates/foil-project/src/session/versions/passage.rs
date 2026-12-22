//! Copies bars from another version into the working copy.
//!
//! Notes and automation keep their beats; audio keeps its duration. The two versions may
//! run at different tempos, so audio can end before or after the bars it was placed on.

use super::*;
use crate::session::{
    automation::{self, Curve, Envelope},
    editing::{ClipClipboard, ClipEdit, Operation, Selection},
};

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
}

/// Where a passage comes from and where it lands.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PassagePlacement {
    pub source: Range<Time>,
    /// The bars that are replaced.
    pub target_pulses: Range<u64>,
    pub target: Range<Time>,
    /// Audio keeps its duration, so it may end elsewhere than the bars.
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
        }
    }

    /// Also replaces volume and pan automation in the range.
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
        let audio_end = to
            .start
            .checked_add(Time::from_ticks(from.end.ticks() - from.start.ticks()))
            .map_err(|_| PassageError::Position)?;
        Ok(PassagePlacement {
            source: from,
            target_pulses: self.at..end,
            target: to,
            audio_end,
        })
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
            bring_clips(&version, &mut draft, track, &placement)?;
            if self.automation {
                for param in [Param::Gain(track), Param::Pan(track)] {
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
        let curve = |envelope: Option<&Envelope>, base: Option<f32>| {
            Some((
                envelope
                    .filter(|envelope| envelope.enabled())
                    .map(|envelope| envelope.points().to_vec())
                    .unwrap_or_default(),
                base?,
            ))
        };
        let (Some(from), Some(to)) = (
            curve(from, source.value(param)),
            curve(to, draft.value(param)),
        ) else {
            return Err(failed);
        };
        let envelope = automation::splice(
            param,
            Curve {
                points: &to.0,
                base: to.1,
            },
            Curve {
                points: &from.0,
                base: from.1,
            },
            self.pulses.clone(),
            self.at,
            draft.tempo,
        )
        .map_err(|_| failed)?;
        Arc::make_mut(&mut draft.mix)
            .envelopes
            .insert(param, envelope);
        Ok(())
    }
}

fn bring_clips(
    version: &Session,
    draft: &mut Session,
    track: ChannelId,
    placement: &PassagePlacement,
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
    edit(
        draft,
        Operation::Paste {
            content: Arc::new(content),
            at: placement.target.start,
            track,
        },
    )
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
            draft
                .channel(take.track())
                .is_some_and(Channel::is_audio_track)
        }) {
            Some(take) => Arc::make_mut(&mut draft.takes).insert(ix, take.clone()),
            None => content.detach_take(id),
        }
    }
}

#[cfg(test)]
mod tests;
