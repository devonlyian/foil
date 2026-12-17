use super::{Locale, Message, sentence};

use foil_project::{
    review::{Block, Preview, Row, Status},
    session::{BRANCH, ChangeId},
};

pub(crate) const PROPOSAL: Message = Message::new("EQ proposal", "EQ 제안");
pub(crate) const NO_PROPOSAL: Message = Message::new(
    "No proposal for this project",
    "이 프로젝트에는 제안이 없습니다",
);
pub(crate) const SCOPE: Message =
    Message::new("Bars 5–8 · Range automation", "5–8마디 · 구간 오토메이션");
pub(crate) const PARAMETER: Message = Message::new("Parameter", "파라미터");
pub(crate) const BEFORE_VALUE: Message = Message::new("Before", "변경 전");
pub(crate) const PROPOSED_VALUE: Message = Message::new("Proposed", "제안 값");
pub(crate) const A_BEFORE: Message = Message::new("A Before", "A 변경 전");
pub(crate) const B_PREVIEW: Message = Message::new("B Preview", "B 미리 듣기");
pub(crate) const LOCATE: Message = Message::new("Locate", "위치 보기");
pub(crate) const CLOSE_COMPARISON: Message = Message::new("Close comparison", "비교 닫기");
pub(crate) const APPLY_SELECTED: Message = Message::new("Apply selected", "선택 적용");
pub(crate) const DISCARD: Message = Message::new("Discard", "폐기");
pub(crate) const DISCARD_HINT: Message = Message::new(
    "Discard pending proposals; applied changes stay in the mix.",
    "대기 중인 제안만 폐기합니다. 적용한 변경은 믹스에 남습니다.",
);
pub(crate) const SELECT_TO_APPLY: Message = Message::new(
    "Check a pending change to apply it.",
    "적용할 변경을 선택하세요.",
);
pub(crate) const RESTORE_OR_UNCHECK: Message = Message::new(
    "Resolve or uncheck blocked changes to apply.",
    "막힌 변경을 해결하거나 선택 해제한 뒤 적용하세요.",
);
pub(crate) const GRAPH: Message = Message::new("EQ range · dB", "EQ 구간 · dB");
pub(crate) const WORKING_BASELINE: Message = Message::new("Working baseline", "현재 기준");
pub(crate) const RANGE_START: Message = Message::new("5.1.1", "5.1.1");
pub(crate) const RANGE_END: Message = Message::new("9.1.1", "9.1.1");
pub(crate) const DETAILS: Message = Message::new("Proposal details", "제안 상세");
pub(crate) const HYPOTHESIS: Message = Message::new(
    "Hypothesis: a small cut in vocal presence and competing piano frequencies could soften the vocal without losing its place in the mix.",
    "가설: 보컬의 존재감 대역과 겹치는 피아노 대역을 조금 줄이면, 믹스에서 보컬을 묻히게 하지 않으면서 소리를 부드럽게 할 수 있습니다.",
);
pub(crate) const UNLOCKED: Message = Message::new(
    "Unlocked bands: Vocal 3.2 kHz and Piano 2.8 kHz.",
    "잠금 해제된 대역: Vocal 3.2 kHz 및 Piano 2.8 kHz.",
);
pub(crate) const PERMISSION: Message = Message::new(
    "Proposal only. Nothing changes in the mix until you apply it.",
    "제안만 표시합니다. 적용하기 전에는 믹스가 바뀌지 않습니다.",
);
pub(crate) const NO_ANALYSIS: Message = Message::new(
    "Preset proposal; no live analysis, model run, or cost data.",
    "미리 준비된 제안입니다. 실시간 분석, 모델 실행 및 비용 정보는 없습니다.",
);
pub(crate) const FOLLOW_UP: Message = Message::new("Follow-up draft", "후속 요청 초안");
pub(crate) const EDIT_HISTORY: Message = Message::new("Project edits", "프로젝트 편집 기록");
pub(crate) const HISTORY_EMPTY: Message = Message::new(
    "No project edits yet. Mixer, clip, and proposal edits appear here.",
    "편집 기록이 없습니다.",
);
pub(crate) const NEXT_UNDO: Message = Message::new("Next undo", "다음 실행 취소");
pub(crate) const NEXT_REDO: Message = Message::new("Next redo", "다음 다시 실행");
pub(crate) const UNDONE: Message = Message::new("Undone", "취소됨");

pub(crate) fn branch(proposal: &str) -> String {
    format!("{BRANCH} → {proposal}")
}

pub(crate) fn selection(locale: Locale, selected: usize, pending: usize) -> String {
    sentence!(
        locale,
        "{selected} of {pending} selected",
        "{pending}개 중 {selected}개 선택"
    )
}

pub(crate) fn result(locale: Locale, applied: usize, discarded: usize) -> String {
    match (applied, discarded) {
        (0, _) => sentence!(locale, "{discarded} discarded", "{discarded}개 폐기"),
        (_, 0) => sentence!(locale, "{applied} applied", "{applied}개 적용"),
        _ => sentence!(
            locale,
            "{applied} applied · {discarded} discarded",
            "{applied}개 적용 · {discarded}개 폐기"
        ),
    }
}

pub(crate) fn parameter(id: ChangeId) -> &'static str {
    match id {
        ChangeId::VocalEq => "Vocal EQ",
        ChangeId::PianoEq => "Piano EQ",
    }
}

pub(crate) fn include(locale: Locale, id: ChangeId) -> String {
    sentence!(
        locale,
        "Include {} in preview and approval",
        "미리 듣기 및 적용에 {} 포함",
        parameter(id)
    )
}

pub(crate) fn locate(locale: Locale, id: ChangeId) -> String {
    sentence!(locale, "Locate {}", "{} 위치 보기", parameter(id))
}

pub(crate) fn db(gain: f32) -> String {
    if gain < 0. {
        format!("−{:.1} dB", -gain)
    } else {
        format!("{gain:.1} dB")
    }
}

pub(crate) fn playhead(locale: Locale, value: f32, delta: Option<f32>) -> String {
    match delta {
        Some(delta) => sentence!(
            locale,
            "Now {} · Δ {}",
            "현재 {} · Δ {}",
            db(value),
            db(delta)
        ),
        None => sentence!(locale, "Now {}", "현재 {}", db(value)),
    }
}

pub(crate) fn resumes(locale: Locale, vocal: f32, piano: f32) -> String {
    let range_end = RANGE_END.in_locale(locale);
    if vocal == piano {
        sentence!(
            locale,
            "Returns to {} at {range_end}",
            "{range_end}에서 {} 값으로 복귀",
            db(vocal)
        )
    } else {
        sentence!(
            locale,
            "At {range_end} · Vocal {} · Piano {}",
            "{range_end}에서 · Vocal {} · Piano {}",
            db(vocal),
            db(piano)
        )
    }
}

pub(crate) fn row_state(locale: Locale, row: Row) -> &'static str {
    match row.status {
        Status::Pending if row.active => {
            Message::new("Previewing", "미리 듣는 중").in_locale(locale)
        }
        Status::Pending => Message::new("Pending", "대기 중").in_locale(locale),
        Status::Applied => Message::new("Applied", "적용됨").in_locale(locale),
        Status::Discarded => Message::new("Discarded", "폐기됨").in_locale(locale),
    }
}

pub(crate) fn phase(locale: Locale, phase: Preview) -> Option<&'static str> {
    match phase {
        Preview::Before => {
            Some(Message::new("Working values only", "현재 값만 사용").in_locale(locale))
        }
        Preview::NoSelection => Some(
            Message::new(
                "Check a pending change to preview it.",
                "미리 들을 변경을 선택하세요.",
            )
            .in_locale(locale),
        ),
        Preview::Blocked => None,
        Preview::Ready => Some(Message::new("Preview ready", "미리 듣기 준비됨").in_locale(locale)),
        Preview::Active => Some(Message::new("Preview active", "미리 듣기 활성").in_locale(locale)),
        Preview::OutsideRange => {
            Some(Message::new("Outside preview range", "미리 듣기 범위 밖").in_locale(locale))
        }
    }
}

pub(crate) fn included(locale: Locale, vocal: bool, piano: bool) -> Option<&'static str> {
    match (vocal, piano) {
        (true, true) => Some(
            Message::new(
                "B includes Vocal EQ and Piano EQ",
                "B에 Vocal EQ 및 Piano EQ 포함",
            )
            .in_locale(locale),
        ),
        (true, false) => {
            Some(Message::new("B includes Vocal EQ", "B에 Vocal EQ 포함").in_locale(locale))
        }
        (false, true) => {
            Some(Message::new("B includes Piano EQ", "B에 Piano EQ 포함").in_locale(locale))
        }
        (false, false) => None,
    }
}

pub(crate) fn block(locale: Locale, row: Row, block: Block) -> String {
    match block {
        Block::EqBypassed => Message::new(
            "EQ bypassed. Enable EQ for this channel.",
            "EQ를 우회 중입니다. 이 채널의 EQ를 켜세요.",
        )
        .in_locale(locale)
        .into(),
        Block::ChannelMuted => Message::new(
            "Channel muted. Unmute this channel.",
            "채널이 음소거되었습니다. 채널 음소거를 해제하세요.",
        )
        .in_locale(locale)
        .into(),
        Block::MasterMuted => Message::new(
            "Master muted. Unmute Master.",
            "마스터가 음소거되었습니다. Master 음소거를 해제하세요.",
        )
        .in_locale(locale)
        .into(),
        Block::OtherSolo => Message::new(
            "Another track is soloed. Solo this channel too or clear the other solos.",
            "다른 트랙이 솔로 상태입니다. 이 채널도 솔로로 설정하거나 다른 솔로를 해제하세요.",
        )
        .in_locale(locale)
        .into(),
        Block::Conflict => sentence!(
            locale,
            "EQ changed. Working: {}; proposed: {}. Uncheck this change or discard pending changes.",
            "EQ가 변경되었습니다. 현재 값: {}, 제안 값: {}. 이 변경을 선택 해제하거나 대기 중인 변경을 폐기하세요.",
            db(row.working_db),
            db(row.proposed.db)
        ),
    }
}
