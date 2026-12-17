use std::sync::Arc;

use crate::{
    review::{Decision, Status},
    session::{
        Automation, ChangeId, Channel, ChannelId, DeviceId, ImportDelta, Param, RecordDelta,
        RecordingRebases, editing::ClipDelta, media::RelinkDelta, midi::MidiDelta,
        routing::RoutingDelta, versions::RestoreDelta,
    },
};

#[derive(Clone, Copy, Debug)]
pub enum Switch {
    Mute(ChannelId),
    Solo(ChannelId),
    Bypass(ChannelId, DeviceId),
}
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct DecisionEdit {
    pub(crate) id: ChangeId,
    pub(crate) before: Decision,
    pub(crate) original: Option<Automation>,
    pub(crate) proposal: Automation,
}

impl DecisionEdit {
    pub const fn proposal(&self) -> Automation {
        self.proposal
    }
}

#[derive(Debug, Clone)]
pub enum Edit {
    Value {
        param: Param,
        before: f32,
        after: f32,
    },
    Toggle {
        switch: Switch,
        before: bool,
    },
    Batch {
        status: Status,
        changes: [Option<DecisionEdit>; 2],
    },
    Tempo(Arc<MidiDelta>),
    Midi(Arc<MidiDelta>),
    ApprovedMidi(Arc<crate::session::proposal::ApprovedMidiDelta>),
    Import(Arc<ImportDelta>),
    AddAudioTrack(Arc<Channel>),
    RecordPass(Arc<RecordDelta>),
    RecordCombined(Arc<RecordDelta>, Arc<MidiDelta>),
    Comp(Arc<RecordDelta>),
    Clips(Arc<ClipDelta>),
    Relink(Arc<RelinkDelta>),
    Restore(Arc<RestoreDelta>),
    Routing(Arc<RoutingDelta>),
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct History {
    entries: Arc<Vec<Edit>>,
    serials: Arc<Vec<u64>>,
    cursor: usize,
    next_serial: u64,
    saved: Option<u64>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            entries: Arc::default(),
            serials: Arc::default(),
            cursor: 0,
            next_serial: 1,
            saved: Some(0),
        }
    }
}

impl History {
    pub(crate) fn head(&self) -> u64 {
        if self.cursor == 0 {
            0
        } else {
            self.serials[self.cursor - 1]
        }
    }

    pub fn is_saved(&self) -> bool {
        self.saved == Some(self.head())
    }

    pub(crate) const fn saved_serial(&self) -> Option<u64> {
        self.saved
    }

    pub(crate) fn set_saved(&mut self, serial: Option<u64>) {
        self.saved = serial;
    }

    pub fn past(&self) -> &[Edit] {
        &self.entries[..self.cursor]
    }
    pub fn future(&self) -> &[Edit] {
        &self.entries[self.cursor..]
    }
    pub(crate) fn rebase_recordings(&mut self, changes: &RecordingRebases<'_>) {
        for edit in Arc::make_mut(&mut self.entries) {
            match edit {
                Edit::Import(delta) => ImportDelta::rebase_recordings(delta, changes),
                Edit::RecordPass(delta) | Edit::RecordCombined(delta, _) | Edit::Comp(delta) => {
                    RecordDelta::rebase_recordings(delta, changes);
                }
                Edit::Relink(delta) => RelinkDelta::rebase_recordings(delta, changes),
                Edit::Restore(delta) => RestoreDelta::rebase_recordings(delta, changes),
                _ => {}
            }
        }
    }

    pub(crate) fn push(&mut self, edit: Edit) {
        let entries = Arc::make_mut(&mut self.entries);
        let serials = Arc::make_mut(&mut self.serials);
        entries.truncate(self.cursor);
        serials.truncate(self.cursor);
        entries.push(edit);
        serials.push(self.next_serial);
        self.next_serial += 1;
        self.cursor += 1;
    }
    pub(crate) fn step(&mut self, forward: bool) -> Option<Edit> {
        if forward {
            let edit = self.future().first()?.clone();
            self.cursor += 1;
            Some(edit)
        } else {
            let edit = self.past().last()?.clone();
            self.cursor -= 1;
            Some(edit)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::session::{ChannelId, Command, Param, Session};

    #[test]
    fn undo_and_redo_cross_the_save_point_without_reusing_a_discarded_point() {
        let mut session = Session::empty();
        let gain = Param::Gain(ChannelId::Master);

        session.execute(Command::Set(gain, -6.)).unwrap();
        session.mark_saved(session.save_point());
        assert!(!session.dirty());

        session.execute(Command::Undo).unwrap();
        assert!(session.dirty());
        session.execute(Command::Redo).unwrap();
        assert!(!session.dirty());

        session.execute(Command::Undo).unwrap();
        session.execute(Command::Set(gain, -12.)).unwrap();
        assert!(session.dirty());
        assert!(session.history().future().is_empty());
        session.execute(Command::Undo).unwrap();
        assert!(session.dirty());
    }

    #[test]
    fn saving_a_snapshot_does_not_mark_later_edits_saved() {
        let mut session = Session::empty();
        session.execute(Command::Mute(ChannelId::Master)).unwrap();
        let snapshot = session.save_point();
        session.execute(Command::Mute(ChannelId::Master)).unwrap();
        session.mark_saved(snapshot);
        assert!(session.dirty());

        session.execute(Command::Undo).unwrap();
        assert!(session.muted(ChannelId::Master));
        assert!(!session.dirty());
    }

    #[test]
    fn a_recovered_session_has_no_save_point_and_ignores_foreign_points() {
        let mut session = Session::empty();
        session.mark_unsaved();
        session.mark_saved(Session::empty().save_point());
        session.execute(Command::Mute(ChannelId::Master)).unwrap();
        session.execute(Command::Undo).unwrap();
        assert!(session.dirty());

        session.mark_saved(session.save_point());
        assert!(!session.dirty());
    }
}
