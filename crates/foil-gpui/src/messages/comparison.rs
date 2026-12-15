use foil_project::{
    review::{Block, Preview, Row, Status},
    session::{BRANCH, ChangeId},
};

pub(crate) const PROPOSAL: &str = "EQ proposal";
pub(crate) const NO_PROPOSAL: &str = "No proposal for this project";
pub(crate) const SCOPE: &str = "Bars 5–8 · Range automation";
pub(crate) const PARAMETER: &str = "Parameter";
pub(crate) const BEFORE_VALUE: &str = "Before";
pub(crate) const PROPOSED_VALUE: &str = "Proposed";
pub(crate) const A_BEFORE: &str = "A Before";
pub(crate) const B_PREVIEW: &str = "B Preview";
pub(crate) const LOCATE: &str = "Locate";
pub(crate) const CLOSE_COMPARISON: &str = "Close comparison";
pub(crate) const APPLY_SELECTED: &str = "Apply selected";
pub(crate) const DISCARD: &str = "Discard";
pub(crate) const DISCARD_HINT: &str = "Discard pending proposals; applied changes stay in the mix.";
pub(crate) const SELECT_TO_APPLY: &str = "Check a pending change to apply it.";
pub(crate) const RESTORE_OR_UNCHECK: &str = "Resolve or uncheck blocked changes to apply.";
pub(crate) const GRAPH: &str = "EQ range · dB";
pub(crate) const WORKING_BASELINE: &str = "Working baseline";
pub(crate) const RANGE_START: &str = "5.1.1";
pub(crate) const RANGE_END: &str = "9.1.1";
pub(crate) const DETAILS: &str = "Proposal details";
pub(crate) const HYPOTHESIS: &str = "Hypothesis: a small cut in vocal presence and competing piano frequencies could soften the vocal without losing its place in the mix.";
pub(crate) const UNLOCKED: &str = "Unlocked bands: Vocal 3.2 kHz and Piano 2.8 kHz.";
pub(crate) const PERMISSION: &str = "Proposal only. Nothing changes in the mix until you apply it.";
pub(crate) const NO_ANALYSIS: &str = "Preset proposal; no live analysis, model run, or cost data.";
pub(crate) const FOLLOW_UP: &str = "Follow-up draft";
pub(crate) const EDIT_HISTORY: &str = "Project edits";
pub(crate) const HISTORY_EMPTY: &str =
    "No project edits yet. Mixer, clip, and proposal edits appear here.";
pub(crate) const NEXT_UNDO: &str = "Next undo";
pub(crate) const NEXT_REDO: &str = "Next redo";
pub(crate) const UNDONE: &str = "Undone";

pub(crate) fn branch(proposal: &str) -> String {
    format!("{BRANCH} → {proposal}")
}

pub(crate) fn selection(selected: usize, pending: usize) -> String {
    format!("{selected} of {pending} selected")
}

pub(crate) fn result(applied: usize, discarded: usize) -> String {
    match (applied, discarded) {
        (0, _) => format!("{discarded} discarded"),
        (_, 0) => format!("{applied} applied"),
        _ => format!("{applied} applied · {discarded} discarded"),
    }
}

pub(crate) fn parameter(id: ChangeId) -> &'static str {
    match id {
        ChangeId::VocalEq => "Vocal EQ",
        ChangeId::PianoEq => "Piano EQ",
    }
}

pub(crate) fn include(id: ChangeId) -> String {
    format!("Include {} in preview and approval", parameter(id))
}

pub(crate) fn locate(id: ChangeId) -> String {
    format!("Locate {}", parameter(id))
}

pub(crate) fn db(gain: f32) -> String {
    if gain < 0. {
        format!("−{:.1} dB", -gain)
    } else {
        format!("{gain:.1} dB")
    }
}

pub(crate) fn playhead(value: f32, delta: Option<f32>) -> String {
    match delta {
        Some(delta) => format!("Now {} · Δ {}", db(value), db(delta)),
        None => format!("Now {}", db(value)),
    }
}

pub(crate) fn resumes(vocal: f32, piano: f32) -> String {
    if vocal == piano {
        format!("Returns to {} at {RANGE_END}", db(vocal))
    } else {
        format!("At {RANGE_END} · Vocal {} · Piano {}", db(vocal), db(piano))
    }
}

pub(crate) fn row_state(row: Row) -> &'static str {
    match row.status {
        Status::Pending if row.active => "Previewing",
        Status::Pending => "Pending",
        Status::Applied => "Applied",
        Status::Discarded => "Discarded",
    }
}

pub(crate) fn phase(phase: Preview) -> Option<&'static str> {
    match phase {
        Preview::Before => Some("Working values only"),
        Preview::NoSelection => Some("Check a pending change to preview it."),
        Preview::Blocked => None,
        Preview::Ready => Some("Preview ready"),
        Preview::Active => Some("Preview active"),
        Preview::OutsideRange => Some("Outside preview range"),
    }
}

pub(crate) fn included(vocal: bool, piano: bool) -> Option<&'static str> {
    match (vocal, piano) {
        (true, true) => Some("B includes Vocal EQ and Piano EQ"),
        (true, false) => Some("B includes Vocal EQ"),
        (false, true) => Some("B includes Piano EQ"),
        (false, false) => None,
    }
}

pub(crate) fn block(row: Row, block: Block) -> String {
    match block {
        Block::EqBypassed => "EQ bypassed. Enable EQ for this channel.".into(),
        Block::ChannelMuted => "Channel muted. Unmute this channel.".into(),
        Block::MasterMuted => "Master muted. Unmute Master.".into(),
        Block::OtherSolo => {
            "Another track is soloed. Solo this channel too or clear the other solos.".into()
        }
        Block::Conflict => format!(
            "EQ changed. Working: {}; proposed: {}. Uncheck this change or discard pending changes.",
            db(row.working_db),
            db(row.proposed.db)
        ),
    }
}
