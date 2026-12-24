use super::{Locale, catalog, sentence};

use foil_project::{
    review::{Block, Preview, Row, Status},
    session::{BRANCH, ChangeId},
};

catalog! { "comparison":
    pub(crate) const PROPOSAL = "EQ proposal", "EQ 제안";
    pub(crate) const NO_PROPOSAL = "No proposal for this project", "이 프로젝트에는 제안이 없습니다";
    pub(crate) const SCOPE = "Bars 5–8 · Range automation", "5–8마디 · 구간 오토메이션";
    pub(crate) const PARAMETER = "Parameter", "파라미터";
    pub(crate) const BEFORE_VALUE = "Before", "변경 전";
    pub(crate) const PROPOSED_VALUE = "Proposed", "제안 값";
    pub(crate) const A_BEFORE = "A Before", "A 변경 전";
    pub(crate) const B_PREVIEW = "B Preview", "B 미리 듣기";
    pub(crate) const LOCATE = "Locate", "위치 보기";
    pub(crate) const CLOSE_COMPARISON = "Close comparison", "비교 닫기";
    pub(crate) const APPLY_SELECTED = "Apply selected", "선택 적용";
    pub(crate) const DISCARD = "Discard", "폐기";
    pub(crate) const DISCARD_HINT =
        "Discard pending proposals; applied changes stay in the mix.",
        "대기 중인 제안만 폐기합니다. 적용한 변경은 믹스에 남습니다.";
    pub(crate) const SELECT_TO_APPLY = "Check a pending change to apply it.", "적용할 변경을 선택하세요.";
    pub(crate) const RESTORE_OR_UNCHECK =
        "Resolve or uncheck blocked changes to apply.",
        "막힌 변경을 해결하거나 선택 해제한 뒤 적용하세요.";
    pub(crate) const GRAPH = "EQ range · dB", "EQ 구간 · dB";
    pub(crate) const WORKING_BASELINE = "Working baseline", "현재 기준";
    pub(crate) const RANGE_START = "5.1.1", "5.1.1";
    pub(crate) const RANGE_END = "9.1.1", "9.1.1";
    pub(crate) const DETAILS = "Proposal details", "제안 상세";
    pub(crate) const HYPOTHESIS =
        "Hypothesis: a small cut in vocal presence and competing piano frequencies could soften the vocal without losing its place in the mix.",
        "가설: 보컬의 존재감 대역과 겹치는 피아노 대역을 조금 줄이면, 믹스에서 보컬을 묻히게 하지 않으면서 소리를 부드럽게 할 수 있습니다.";
    pub(crate) const UNLOCKED =
        "Unlocked bands: Vocal 3.2 kHz and Piano 2.8 kHz.",
        "잠금 해제된 대역: Vocal 3.2 kHz 및 Piano 2.8 kHz.";
    pub(crate) const PERMISSION =
        "Proposal only. Nothing changes in the mix until you apply it.",
        "제안만 표시합니다. 적용하기 전에는 믹스가 바뀌지 않습니다.";
    pub(crate) const NO_ANALYSIS =
        "Preset proposal; no live analysis, model run, or cost data.",
        "미리 준비된 제안입니다. 실시간 분석, 모델 실행 및 비용 정보는 없습니다.";
    pub(crate) const FOLLOW_UP = "Follow-up draft", "후속 요청 초안";
    pub(crate) const EDIT_HISTORY = "Project edits", "프로젝트 편집 기록";
    pub(crate) const HISTORY_EMPTY =
        "No project edits yet. Mixer, clip, and proposal edits appear here.",
        "편집 기록이 없습니다.";
    pub(crate) const NEXT_UNDO = "Next undo", "다음 실행 취소";
    pub(crate) const NEXT_REDO = "Next redo", "다음 다시 실행";
    pub(crate) const UNDONE = "Undone", "취소됨";
    pub(crate) const SELECTION = "{selected} of {pending} selected", "{pending}개 중 {selected}개 선택";
    pub(crate) const RESULT_DISCARDED = "{discarded} discarded", "{discarded}개 폐기";
    pub(crate) const RESULT_APPLIED = "{applied} applied", "{applied}개 적용";
    pub(crate) const RESULT_MIXED =
        "{applied} applied · {discarded} discarded",
        "{applied}개 적용 · {discarded}개 폐기";
    pub(crate) const INCLUDE_PARAMETER =
        "Include {parameter} in preview and approval",
        "미리 듣기 및 적용에 {parameter} 포함";
    pub(crate) const LOCATE_PARAMETER = "Locate {parameter}", "{parameter} 위치 보기";
    pub(crate) const PLAYHEAD_DELTA = "Now {value} · Δ {delta}", "현재 {value} · Δ {delta}";
    pub(crate) const PLAYHEAD = "Now {value}", "현재 {value}";
    pub(crate) const RESUMES_VALUE =
        "Returns to {value} at {range_end}",
        "{range_end}에서 {value} 값으로 복귀";
    pub(crate) const RESUMES_VALUES =
        "At {range_end} · Vocal {vocal} · Piano {piano}",
        "{range_end}에서 · Vocal {vocal} · Piano {piano}";
    pub(crate) const ROW_PREVIEWING = "Previewing", "미리 듣는 중";
    pub(crate) const ROW_PENDING = "Pending", "대기 중";
    pub(crate) const ROW_APPLIED = "Applied", "적용됨";
    pub(crate) const ROW_DISCARDED = "Discarded", "폐기됨";
    pub(crate) const WORKING_ONLY = "Working values only", "현재 값만 사용";
    pub(crate) const SELECT_TO_PREVIEW =
        "Check a pending change to preview it.",
        "미리 들을 변경을 선택하세요.";
    pub(crate) const PREVIEW_READY = "Preview ready", "미리 듣기 준비됨";
    pub(crate) const PREVIEW_ACTIVE = "Preview active", "미리 듣기 활성";
    pub(crate) const OUTSIDE_PREVIEW_RANGE = "Outside preview range", "미리 듣기 범위 밖";
    pub(crate) const INCLUDES_BOTH =
        "B includes Vocal EQ and Piano EQ",
        "B에 Vocal EQ 및 Piano EQ 포함";
    pub(crate) const INCLUDES_VOCAL = "B includes Vocal EQ", "B에 Vocal EQ 포함";
    pub(crate) const INCLUDES_PIANO = "B includes Piano EQ", "B에 Piano EQ 포함";
    pub(crate) const EQ_BYPASSED =
        "EQ bypassed. Enable EQ for this channel.",
        "EQ를 우회 중입니다. 이 채널의 EQ를 켜세요.";
    pub(crate) const CHANNEL_MUTED =
        "Channel muted. Unmute this channel.",
        "채널이 음소거되었습니다. 채널 음소거를 해제하세요.";
    pub(crate) const MASTER_MUTED =
        "Master muted. Unmute Master.",
        "마스터가 음소거되었습니다. Master 음소거를 해제하세요.";
    pub(crate) const OTHER_SOLO =
        "Another track is soloed. Solo this channel too or clear the other solos.",
        "다른 트랙이 솔로 상태입니다. 이 채널도 솔로로 설정하거나 다른 솔로를 해제하세요.";
    pub(crate) const EQ_CONFLICT =
        "EQ changed. Working: {working}; proposed: {proposed}. Uncheck this change or discard pending changes.",
        "EQ가 변경되었습니다. 현재 값: {working}, 제안 값: {proposed}. 이 변경을 선택 해제하거나 대기 중인 변경을 폐기하세요.";
}

pub(crate) fn branch(proposal: &str) -> String {
    format!("{BRANCH} → {proposal}")
}

pub(crate) fn selection(locale: Locale, selected: usize, pending: usize) -> String {
    sentence!(locale, SELECTION, selected, pending)
}

pub(crate) fn result(locale: Locale, applied: usize, discarded: usize) -> String {
    match (applied, discarded) {
        (0, _) => sentence!(locale, RESULT_DISCARDED, discarded),
        (_, 0) => sentence!(locale, RESULT_APPLIED, applied),
        _ => sentence!(locale, RESULT_MIXED, applied, discarded),
    }
}

pub(crate) fn parameter(id: ChangeId) -> &'static str {
    match id {
        ChangeId::VocalEq => "Vocal EQ",
        ChangeId::PianoEq => "Piano EQ",
    }
}

pub(crate) fn include(locale: Locale, id: ChangeId) -> String {
    sentence!(locale, INCLUDE_PARAMETER, parameter = parameter(id))
}

pub(crate) fn locate(locale: Locale, id: ChangeId) -> String {
    sentence!(locale, LOCATE_PARAMETER, parameter = parameter(id))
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
        Some(delta) => sentence!(locale, PLAYHEAD_DELTA, value = db(value), delta = db(delta)),
        None => sentence!(locale, PLAYHEAD, value = db(value)),
    }
}

pub(crate) fn resumes(locale: Locale, vocal: f32, piano: f32) -> String {
    let range_end = RANGE_END.in_locale(locale);
    if vocal == piano {
        sentence!(locale, RESUMES_VALUE, value = db(vocal), range_end)
    } else {
        sentence!(
            locale,
            RESUMES_VALUES,
            range_end,
            vocal = db(vocal),
            piano = db(piano),
        )
    }
}

pub(crate) fn row_state(locale: Locale, row: Row) -> &'static str {
    match row.status {
        Status::Pending if row.active => ROW_PREVIEWING,
        Status::Pending => ROW_PENDING,
        Status::Applied => ROW_APPLIED,
        Status::Discarded => ROW_DISCARDED,
    }
    .in_locale(locale)
}

pub(crate) fn phase(locale: Locale, phase: Preview) -> Option<&'static str> {
    let message = match phase {
        Preview::Before => WORKING_ONLY,
        Preview::NoSelection => SELECT_TO_PREVIEW,
        Preview::Blocked => return None,
        Preview::Ready => PREVIEW_READY,
        Preview::Active => PREVIEW_ACTIVE,
        Preview::OutsideRange => OUTSIDE_PREVIEW_RANGE,
    };
    Some(message.in_locale(locale))
}

pub(crate) fn included(locale: Locale, vocal: bool, piano: bool) -> Option<&'static str> {
    let message = match (vocal, piano) {
        (true, true) => INCLUDES_BOTH,
        (true, false) => INCLUDES_VOCAL,
        (false, true) => INCLUDES_PIANO,
        (false, false) => return None,
    };
    Some(message.in_locale(locale))
}

pub(crate) fn block(locale: Locale, row: Row, block: Block) -> String {
    let message = match block {
        Block::EqBypassed => EQ_BYPASSED,
        Block::ChannelMuted => CHANNEL_MUTED,
        Block::MasterMuted => MASTER_MUTED,
        Block::OtherSolo => OTHER_SOLO,
        Block::Conflict => {
            return sentence!(
                locale,
                EQ_CONFLICT,
                working = db(row.working_db),
                proposed = db(row.proposed.db),
            );
        }
    };
    message.in_locale(locale).into()
}
