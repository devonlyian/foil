use std::sync::Arc;

use crate::{
    review::{Decision, Status},
    session::{
        Automation, ChangeId, Channel, ChannelId, DeviceId, EffectDelta, ImportDelta, Param,
        RecordDelta, RecordingRebases, editing::ClipDelta, media::RelinkDelta, midi::MidiDelta,
        print::PrintDelta, routing::RoutingDelta, timing::TimingDelta, versions::RestoreDelta,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Switch {
    Mute(ChannelId),
    Solo(ChannelId),
    /// Keeps a channel open while others are soloed.
    SoloSafe(ChannelId),
    /// Opens a channel although a group it plays through is muted.
    Open(ChannelId),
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
    Automation(crate::session::automation::AutomationDelta),
    Value {
        param: Param,
        before: f32,
        after: f32,
    },
    Toggle {
        switch: Switch,
        before: bool,
    },
    /// Pressing M or S, or changing solo safe, where that takes more than that switch. Holds
    /// whether it is on afterwards and what each changed switch became.
    Press {
        switch: Switch,
        on: bool,
        changes: Arc<[(Switch, bool)]>,
    },
    /// Nonempty batch containing only the switches whose state changed.
    Switches {
        switches: Arc<[Switch]>,
        on: bool,
    },
    Batch {
        status: Status,
        changes: [Option<DecisionEdit>; 2],
    },
    Tempo(Arc<TimingDelta>),
    Markers(Arc<TimingDelta>),
    AudioTiming(Arc<TimingDelta>),
    Midi(Arc<MidiDelta>),
    Approved(Arc<crate::session::proposal::ApprovedDelta>),
    Import(Arc<ImportDelta>),
    AddAudioTrack(Arc<Channel>),
    RecordPass(Arc<RecordDelta>),
    RecordCombined(Arc<RecordDelta>, Arc<MidiDelta>),
    Comp(Arc<RecordDelta>),
    Clips(Arc<ClipDelta>),
    Relink(Arc<RelinkDelta>),
    Restore(Arc<RestoreDelta>),
    Routing(Arc<RoutingDelta>),
    Effect(Arc<EffectDelta>),
    Print(Arc<PrintDelta>),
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
                Edit::Print(delta) => PrintDelta::rebase_recordings(delta, changes),
                Edit::Tempo(delta) | Edit::Markers(delta) | Edit::AudioTiming(delta) => {
                    TimingDelta::rebase_recordings(delta, changes)
                }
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
    use super::{Edit, Switch};
    use crate::session::{
        ChannelId, Command, Param, Session,
        routing::{AuKey, PluginKey, PluginState, RoutingEdit, RoutingOp},
    };

    fn delay() -> PluginState {
        let key = AuKey::new(
            u32::from_be_bytes(*b"aufx"),
            u32::from_be_bytes(*b"dely"),
            u32::from_be_bytes(*b"appl"),
        );
        PluginState::new(
            PluginKey::AudioUnit {
                component: key,
                version: 1,
            },
            "Delay",
            Default::default(),
        )
    }

    fn route(session: &mut Session, op: RoutingOp) {
        session
            .execute(Command::Routing(RoutingEdit::new(session, op)))
            .unwrap();
    }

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
    fn clear_mute_releases_only_muted_sources_in_one_edit() {
        let mut session = Session::empty();
        for _ in 0..3 {
            session.execute(Command::AddAudioTrack).unwrap();
        }
        let first = session.channels()[0].id();
        let second = session.channels()[1].id();
        let untouched = session.channels()[2].id();
        route(
            &mut session,
            RoutingOp::AddReturn {
                source: None,
                unit: delay(),
            },
        );
        let fx = session.channels()[3].id();
        for id in [first, second, ChannelId::Master, fx] {
            session.execute(Command::Mute(id)).unwrap();
        }
        assert!(session.any_source_muted());
        let before = session.history().past().len();

        session.execute(Command::ClearMute).unwrap();
        assert!(!session.muted(first));
        assert!(!session.muted(second));
        assert!(session.muted(ChannelId::Master));
        assert!(session.muted(fx));
        assert!(!session.any_source_muted());
        assert!(matches!(
            &session.history().past()[before..],
            [Edit::Switches { switches, on: false }]
                if switches.as_ref() == [Switch::Mute(first), Switch::Mute(second)]
        ));

        let revision = session.revision();
        session.execute(Command::ClearMute).unwrap();
        assert_eq!(session.revision(), revision);

        session.execute(Command::Undo).unwrap();
        assert!(session.muted(first));
        assert!(session.muted(second));
        assert!(!session.muted(untouched));
        assert!(session.muted(ChannelId::Master));
        assert!(session.muted(fx));

        session.execute(Command::Redo).unwrap();
        assert!(!session.any_source_muted());
        assert!(session.muted(ChannelId::Master));
        assert!(session.muted(fx));
    }

    #[test]
    fn clear_solo_without_soloed_sources_preserves_revision_and_history() {
        let mut session = Session::empty();
        session.execute(Command::Mute(ChannelId::Master)).unwrap();
        session.execute(Command::Undo).unwrap();
        let revision = session.revision();

        session.execute(Command::ClearSolo).unwrap();

        assert_eq!(session.revision(), revision);
        assert!(session.history().past().is_empty());
        assert!(matches!(
            session.history().future(),
            [Edit::Toggle {
                switch: Switch::Mute(ChannelId::Master),
                before: false
            }]
        ));
        session.execute(Command::Redo).unwrap();
        assert!(session.muted(ChannelId::Master));
    }

    #[test]
    fn clear_solo_releases_both_tracks_in_one_undo_step() {
        let mut session = Session::demo();
        session.execute(Command::Solo(ChannelId::Vocal)).unwrap();
        session.execute(Command::Solo(ChannelId::Piano)).unwrap();
        assert!(session.has_solo());
        let before = session.history().past().len();

        session.execute(Command::ClearSolo).unwrap();
        assert!(!session.solo(ChannelId::Vocal));
        assert!(!session.solo(ChannelId::Piano));
        assert!(!session.has_solo());
        assert!(matches!(
            &session.history().past()[before..],
            [Edit::Switches { switches, on: false }]
                if switches.as_ref() == [Switch::Solo(ChannelId::Vocal), Switch::Solo(ChannelId::Piano)]
        ));

        session.execute(Command::Undo).unwrap();
        assert!(session.solo(ChannelId::Vocal));
        assert!(session.solo(ChannelId::Piano));
        assert!(!session.solo(ChannelId::Strings));
    }

    #[test]
    fn set_switches_restores_released_mutes_without_touching_other_tracks() {
        let mut session = Session::empty();
        for _ in 0..4 {
            session.execute(Command::AddAudioTrack).unwrap();
        }
        let [first, second, already_restored, newly_muted] =
            [0, 1, 2, 3].map(|i| session.channels()[i].id());
        for channel in [first, second, already_restored] {
            session.execute(Command::Mute(channel)).unwrap();
        }
        let mut released: Vec<_> = session
            .muted_sources()
            .into_iter()
            .map(Switch::Mute)
            .collect();
        session.execute(Command::ClearMute).unwrap();
        assert!(session.muted_sources().is_empty());
        for channel in [already_restored, newly_muted] {
            session.execute(Command::Mute(channel)).unwrap();
        }
        let invalid = ChannelId::Track(u64::MAX);
        released.extend([Switch::Mute(invalid), Switch::Mute(first)]);
        let before = session.history().past().len();

        session
            .execute(Command::SetSwitches(released.into(), true))
            .unwrap();

        assert_eq!(
            session.muted_sources(),
            [first, second, already_restored, newly_muted]
        );
        assert!(!session.muted(invalid));
        assert!(matches!(
            &session.history().past()[before..],
            [Edit::Switches { switches, on: true }]
                if switches.as_ref() == [Switch::Mute(first), Switch::Mute(second)]
        ));
        session.execute(Command::Undo).unwrap();
        assert_eq!(session.muted_sources(), [already_restored, newly_muted]);
        session.execute(Command::Redo).unwrap();
        assert_eq!(
            session.muted_sources(),
            [first, second, already_restored, newly_muted]
        );
    }

    #[test]
    fn bypass_all_and_reactivate_preserve_inserts_that_were_already_bypassed() {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let track = session.channels()[0].id();
        route(
            &mut session,
            RoutingOp::Insert {
                channel: track,
                index: 0,
                unit: delay(),
            },
        );
        route(
            &mut session,
            RoutingOp::AddReturn {
                source: None,
                unit: delay(),
            },
        );
        let fx = session.channels()[1].id();
        let master = ChannelId::Master;
        route(
            &mut session,
            RoutingOp::Insert {
                channel: master,
                index: 0,
                unit: delay(),
            },
        );
        let off = session.channel(track).unwrap().inserts()[0];
        let active = [
            (fx, session.channel(fx).unwrap().inserts()[0]),
            (master, session.channel(master).unwrap().inserts()[0]),
        ];
        session.execute(Command::Bypass(track, off)).unwrap();
        assert_eq!(session.active_inserts(), active);
        let switches: Vec<_> = active
            .into_iter()
            .map(|(c, d)| Switch::Bypass(c, d))
            .collect();
        let before = session.history().past().len();

        session.execute(Command::BypassAllInserts).unwrap();
        assert!(session.active_inserts().is_empty());
        assert!(session.has_inserts());
        assert!(matches!(
            &session.history().past()[before..],
            [Edit::Switches { switches: changed, on: true }]
                if changed.as_ref() == switches.as_slice()
        ));

        session
            .execute(Command::SetSwitches(switches.into(), false))
            .unwrap();
        assert_eq!(session.active_inserts(), active);
        assert!(session.bypassed(track, off));
        assert_eq!(session.history().past().len(), before + 2);

        session.execute(Command::Undo).unwrap();
        assert!(session.active_inserts().is_empty());
        session.execute(Command::Undo).unwrap();
        assert_eq!(session.active_inserts(), active);
        assert!(session.bypassed(track, off));
        session.execute(Command::Redo).unwrap();
        assert!(session.active_inserts().is_empty());
        session.execute(Command::Redo).unwrap();
        assert_eq!(session.active_inserts(), active);
        assert!(session.bypassed(track, off));
    }

    #[test]
    fn bypass_all_without_active_inserts_preserves_revision_and_history() {
        let mut session = Session::empty();
        let revision = session.revision();
        session.execute(Command::BypassAllInserts).unwrap();
        assert_eq!(session.revision(), revision);
        assert!(session.history().past().is_empty());

        let master = ChannelId::Master;
        route(
            &mut session,
            RoutingOp::Insert {
                channel: master,
                index: 0,
                unit: delay(),
            },
        );
        let device = session.channel(master).unwrap().inserts()[0];
        session.execute(Command::Bypass(master, device)).unwrap();
        session.execute(Command::Mute(master)).unwrap();
        session.execute(Command::Undo).unwrap();
        let revision = session.revision();
        let before = session.history().past().len();

        session.execute(Command::BypassAllInserts).unwrap();

        assert_eq!(session.revision(), revision);
        assert_eq!(session.history().past().len(), before);
        session.execute(Command::Redo).unwrap();
        assert!(session.muted(master));
        assert!(session.bypassed(master, device));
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
