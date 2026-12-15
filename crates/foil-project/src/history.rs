use std::sync::Arc;

use crate::{
    review::{Decision, Status},
    session::{Automation, ChangeId, ChannelId, DeviceId, ImportDelta, Param, editing::ClipDelta},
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
    Import(Arc<ImportDelta>),
    Clips(Arc<ClipDelta>),
}
#[derive(Default)]
#[non_exhaustive]
pub struct History {
    entries: Vec<Edit>,
    cursor: usize,
}
impl History {
    pub fn past(&self) -> &[Edit] {
        &self.entries[..self.cursor]
    }
    pub fn future(&self) -> &[Edit] {
        &self.entries[self.cursor..]
    }
    pub(crate) fn push(&mut self, edit: Edit) {
        self.entries.truncate(self.cursor);
        self.entries.push(edit);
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
