use std::sync::Arc;

use super::{
    Base, Edit, EditError, RecordingRebases, Session,
    versions::{self, SongSnapshot},
};
use crate::time::TempoMap;

mod marker;
pub use marker::{Marker, MarkerBase, MarkerTrack};

#[derive(Clone, Debug)]
pub enum TimingChange {
    Map(TempoMap),
    Markers(MarkerTrack),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimingAction {
    Tempo,
    Meter,
    Markers,
}

#[derive(Clone, Debug)]
pub struct TimingEdit {
    base: Base,
    after: SongSnapshot,
    action: TimingAction,
}

#[derive(Clone, Debug)]
pub struct TimingDelta {
    before: SongSnapshot,
    after: SongSnapshot,
    action: TimingAction,
}

impl TimingDelta {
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
                draft.markers.validate(&map)?;
                let delta = draft.prepare_tempo(&map)?;
                if !delta.is_empty() {
                    draft.write_midi(&delta, true);
                }
                action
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
        })
    }
}

impl Session {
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
        });
        self.push_edit(match edit.action {
            TimingAction::Markers => Edit::Markers(delta),
            TimingAction::Tempo | TimingAction::Meter => Edit::Tempo(delta),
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
