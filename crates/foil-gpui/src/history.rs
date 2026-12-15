use crate::{
    review::{Decision, Status},
    session::*,
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Switch {
    Mute(ChannelId),
    Solo(ChannelId),
    Bypass(ChannelId, DeviceId),
}
#[derive(Clone, Copy)]
pub(crate) struct DecisionEdit {
    pub id: ChangeId,
    pub before: Decision,
    pub original: Option<Automation>,
    pub proposal: Automation,
}
#[derive(Clone, Copy)]
pub(crate) enum Edit {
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
}
impl Edit {
    pub fn description(&self) -> String {
        match self {
            Self::Value { param, after, .. } => match param {
                Param::Gain(c) => format!("{} gain · {after:.1} dB", c.name()),
                Param::Pan(c) => format!("{} pan · {after:.0}", c.name()),
                Param::Send(c, to) => format!("{} → {} · {after:.1} dB", c.name(), to.name()),
                Param::Velocity(c) => format!("{c:?} velocity · {after:.0}%"),
                Param::ClipGain(c) => format!("{c:?} clip gain · {after:.1} dB"),
            },
            Self::Toggle { switch, before } => {
                let state = if *before { "off" } else { "on" };
                match switch {
                    Switch::Mute(c) => format!("{} mute {state}", c.name()),
                    Switch::Solo(c) => format!("{} solo {state}", c.name()),
                    Switch::Bypass(c, d) => format!("{} {} bypass {state}", c.name(), d.name()),
                }
            }
            Self::Batch { status, changes } => {
                let verb = if *status == Status::Applied {
                    "Apply"
                } else {
                    "Discard"
                };
                let names = changes
                    .iter()
                    .flatten()
                    .map(|e| e.proposal.channel.name())
                    .collect::<Vec<_>>()
                    .join(" + ");
                format!("{verb} {names} EQ")
            }
        }
    }
}
#[derive(Default)]
pub(crate) struct History {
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
    pub fn push(&mut self, edit: Edit) {
        self.entries.truncate(self.cursor);
        self.entries.push(edit);
        self.cursor += 1;
    }
    pub fn step(&mut self, forward: bool) -> Option<Edit> {
        if forward {
            let edit = *self.future().first()?;
            self.cursor += 1;
            Some(edit)
        } else {
            let edit = *self.past().last()?;
            self.cursor -= 1;
            Some(edit)
        }
    }
}
