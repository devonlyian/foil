use std::sync::Arc;

use super::{
    Base, ChannelId, ClipId, Edit, EditError, RecordingRebases, Session,
    midi::{MidiEdit, MidiOp, smf::Conductor},
    versions::{self, SongSnapshot},
};
use crate::time::TempoMap;

mod marker;
mod warp;
pub use marker::{Marker, MarkerBase, MarkerTrack};
pub use warp::{
    AudioAnchor, AudioPlacement, AudioTempo, AudioWarp, BeatAnchor, FileTiming, PinnedWarp,
};

#[derive(Clone, Debug)]
pub enum TimingChange {
    Map(TempoMap),
    Markers(MarkerTrack),
    PlayOverlaps(ChannelId, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimingAction {
    Tempo,
    Meter,
    Markers,
    Import,
    PlayOverlaps,
}

#[derive(Clone, Debug)]
pub struct TimingEdit {
    base: Base,
    after: SongSnapshot,
    action: TimingAction,
    added: Box<[(ChannelId, ClipId)]>,
}

#[derive(Clone, Debug)]
pub struct TimingDelta {
    before: SongSnapshot,
    after: SongSnapshot,
    action: TimingAction,
    added: Box<[(ChannelId, ClipId)]>,
}

impl TimingDelta {
    pub fn added(&self) -> &[(ChannelId, ClipId)] {
        &self.added
    }

    pub fn tempo(&self) -> (&TempoMap, &TempoMap) {
        (self.before.tempo(), self.after.tempo())
    }
    pub fn song(&self, forward: bool) -> &SongSnapshot {
        if forward { &self.after } else { &self.before }
    }
    pub fn action(&self) -> TimingAction {
        self.action
    }
    pub(crate) fn rebase_recordings(delta: &mut Arc<Self>, changes: &RecordingRebases<'_>) {
        if versions::refers_to([&delta.before, &delta.after], changes) {
            let delta = Arc::make_mut(delta);
            delta.before.rebase(changes);
            delta.after.rebase(changes);
        }
    }
}

impl TimingEdit {
    pub(super) fn initial(session: &Session, bpm: u16) -> Result<Self, EditError> {
        Self::new(
            session,
            TimingChange::Map(super::midi::initial_tempo(session.tempo(), bpm)?),
        )
    }

    pub fn new(session: &Session, change: TimingChange) -> Result<Self, EditError> {
        if session.is_demo() {
            return Err(EditError::Unavailable);
        }
        let base = Base::read(session);
        let mut draft = base.song.open();
        let action = match change {
            TimingChange::Map(map) => {
                let action = if map.points() != session.tempo().points() {
                    TimingAction::Tempo
                } else {
                    TimingAction::Meter
                };
                draft.retime(&map)?;
                action
            }
            TimingChange::PlayOverlaps(id, enabled) => {
                let index = draft
                    .channels
                    .iter()
                    .position(|track| track.id() == id && id.is_source() && !track.is_instrument())
                    .ok_or(EditError::InvalidTarget(id))?;
                if draft.channels[index].play_overlaps != enabled {
                    Arc::make_mut(&mut draft.channels)[index].play_overlaps = enabled;
                    draft.check_layers()?;
                }
                TimingAction::PlayOverlaps
            }
            TimingChange::Markers(markers) => {
                markers.validate(draft.tempo())?;
                draft.markers = markers;
                TimingAction::Markers
            }
        };
        Ok(Self {
            base,
            after: draft.song_snapshot(),
            action,
            added: Box::default(),
        })
    }

    /// Conductor positions belong to the song. Only the clips carry the drop offset.
    pub fn import_midi(
        session: &Session,
        conductor: &Conductor,
        tracks: Vec<MidiOp>,
    ) -> Result<Self, EditError> {
        if session.is_demo() {
            return Err(EditError::Unavailable);
        }
        if !tracks
            .iter()
            .all(|op| matches!(op, MidiOp::AddTrack{clips,..} if clips.len()==1))
        {
            return Err(EditError::InvalidMidi);
        }
        let base = Base::read(session);
        let mut draft = base.song.open();
        draft.markers = conductor.markers().clone();
        draft.retime(conductor.tempo())?;
        let added = if tracks.is_empty() {
            Box::default()
        } else {
            let delta = draft.preview_midi(&MidiEdit::new(&draft, tracks))?;
            let added = delta
                .after()
                .iter()
                .map(|clip| (clip.channel(), clip.id()))
                .collect();
            draft.write_midi(&delta, true);
            added
        };
        Ok(Self {
            base,
            after: draft.song_snapshot(),
            action: TimingAction::Import,
            added,
        })
    }
}

impl Session {
    pub fn audio_warp(&self, clip: &super::Clip) -> Result<AudioWarp, crate::time::TimeError> {
        use crate::time::TimeError;
        let source = clip.source_time_range().ok_or(TimeError::InvalidBeat)?;
        let start = clip.time_range().ok_or(TimeError::InvalidBeat)?.start;
        let placement = AudioPlacement::new(source, AudioAnchor::Time(start), None, 1_000_000)?;
        AudioWarp::new(&placement, AudioTempo::Fixed, None, self.tempo())
    }

    pub(super) fn check_layers(&self) -> Result<(), EditError> {
        super::check_layers(
            &self.channels,
            self.clips.iter().map(Arc::as_ref),
            &self.crossfades,
        )
    }

    fn retime(&mut self, map: &TempoMap) -> Result<(), EditError> {
        self.markers.validate(map)?;
        if self.tempo() != map {
            let delta = self.prepare_tempo(map)?;
            self.write_midi(&delta, true);
        }
        Ok(())
    }

    pub fn has_empty_timing(&self) -> bool {
        self.clips.is_empty()
            && self.takes.is_empty()
            && self.midi_takes.is_empty()
            && self.mix.frozen.is_empty()
            && self.markers.items().is_empty()
            && self.tempo.is_constant()
            && self.tempo.initial_rate().bpm().fract() == 0.
            && matches!(self.tempo.meters(), [meter] if meter.numerator()==4 && meter.denominator()==4)
    }

    pub(super) fn apply_timing(&mut self, edit: TimingEdit) -> Result<(), EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        if !edit.base.is_current(self) {
            return Err(EditError::StaleTiming);
        }
        if edit.after.matches(self) {
            return Ok(());
        }
        let delta = Arc::new(TimingDelta {
            before: edit.base.song,
            after: edit.after,
            action: edit.action,
            added: edit.added,
        });
        self.push_edit(match edit.action {
            TimingAction::Markers => Edit::Markers(delta),
            TimingAction::PlayOverlaps => Edit::AudioTiming(delta),
            TimingAction::Import
                if delta.added.is_empty() && delta.before.tempo() == delta.after.tempo() =>
            {
                Edit::Markers(delta)
            }
            TimingAction::Tempo | TimingAction::Meter | TimingAction::Import => Edit::Tempo(delta),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{TempoPoint, TempoRate};
    use crate::{
        session::Command,
        time::{MeterChange, Time, Transition},
    };
    use uuid::Uuid;

    fn command(session: &Session, change: TimingChange) -> Command {
        Command::Timing(Box::new(TimingEdit::new(session, change).unwrap()))
    }

    #[test]
    fn tempo_map_one_revision_and_stale_draft_rejection() {
        let mut session = Session::empty();
        let map = TempoMap::new(
            vec![
                TempoPoint::new(
                    0,
                    TempoRate::from_bpm(120.).unwrap(),
                    Transition::Ramp {
                        bend: 17,
                        end: None,
                    },
                ),
                TempoPoint::new(7680, TempoRate::from_bpm(76.125).unwrap(), Transition::Hold),
            ],
            vec![MeterChange::new(1, 3, 4).unwrap()],
        )
        .unwrap();
        let edit = command(&session, TimingChange::Map(map.clone()));
        assert_eq!(
            Session::empty().execute(edit.clone()),
            Err(EditError::StaleTiming)
        );
        assert_eq!(
            Session::demo().execute(edit.clone()),
            Err(EditError::Unavailable)
        );
        session.execute(edit.clone()).unwrap();
        session
            .execute(command(&session, TimingChange::Map(map.clone())))
            .unwrap();
        assert_eq!(session.history().past().len(), 1);
        assert_eq!(session.end_time(), Time::ZERO);
        session.execute(Command::SetTempo(96)).unwrap();
        assert_eq!(
            session.tempo().points()[0].transition(),
            map.points()[0].transition()
        );
        assert_eq!(session.tempo().points()[1], map.points()[1]);
        assert_eq!(session.tempo().meters(), map.meters());
        session.execute(Command::Undo).unwrap();
        assert_eq!(session.tempo(), &map);
        session.execute(Command::Undo).unwrap();
        assert_eq!(session.execute(edit), Err(EditError::StaleTiming));
        assert!(!session.dirty());
        session.execute(Command::Redo).unwrap();
        assert_eq!(session.tempo(), &map);
    }

    #[test]
    fn tempo_map_markers_and_view_do_not_invalidate_audio() {
        let mut session = Session::empty();
        let markers = MarkerTrack::new(
            MarkerBase::Musical,
            vec![Marker::new(Uuid::new_v4(), Arc::from("후렴"), 7680).unwrap()],
        )
        .unwrap();
        let structure = session.structure_revision();
        session
            .execute(command(&session, TimingChange::Markers(markers.clone())))
            .unwrap();
        assert!(session.dirty());
        assert_eq!(session.song_snapshot().open().markers(), &markers);
        let revision = session.revision();
        session.set_tempo_view(45, 185).unwrap();
        assert_eq!(session.revision(), revision);
        assert!(session.set_tempo_view(185, 45).is_err());
        session.execute(Command::Undo).unwrap();
        assert_eq!(session.tempo_view(), (45, 185));
        assert!(session.markers().items().is_empty());
        assert_eq!(session.end_time(), Time::ZERO);
        assert_eq!(session.structure_revision(), structure);
        assert!(session.dirty());
    }
}
