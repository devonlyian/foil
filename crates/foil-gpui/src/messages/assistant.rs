use foil_ai::{
    coordinator::{Charge, ContentCategory, Error, State, UsageSummary},
    provider::{StreamPhase, StreamProgress},
    tools::{PermissionMode, ToolName},
};

use super::{Locale, Message, sentence};

pub const ASK: Message = Message::new("Ask", "질문");
pub const REVIEW: Message = Message::new("Review", "검토");
pub const PLAN: Message = Message::new("Plan", "계획");
pub const AGENT: Message = Message::new("Agent", "에이전트");
pub const SEND: Message = Message::new("Send", "보내기");
pub const REVIEW_SEND: Message = Message::new("Review what will be sent", "전송 내용 확인");
pub const STOP: Message = Message::new("Stop", "중지");
pub const APPLY: Message = Message::new("Apply selected", "선택 적용");
pub const DISCARD: Message = Message::new("Discard", "폐기");
pub const KEEP: Message = Message::new("Keep as branch…", "브랜치로 보관…");
pub const KEEP_CONFIRM: Message =
    Message::new("Keep selected on branch", "선택한 변경을 브랜치에 보관");
pub const BRANCH_NAME: Message = Message::new("Branch name", "브랜치 이름");
pub const BRANCH_KEPT: Message = Message::new(
    "Selected changes saved on a separate branch",
    "선택한 변경을 별도 브랜치에 저장했습니다",
);
pub const RECOMPARE: Message =
    Message::new("Compare with current version", "현재 버전과 다시 비교");
pub const SHOW_COMPARISON: Message = Message::new("Show proposal comparison", "제안 비교 표시");
pub const NEW_REQUEST: Message =
    Message::new("New request on current version", "현재 버전에서 새 요청");
pub const EXCLUDE: Message = Message::new("Exclude group", "그룹 제외");
pub const RUN_PLAN: Message = Message::new("Run plan…", "계획 실행…");
pub const RUN_PLAN_PROMPT: Message = Message::new(
    "Use the approved scope to turn the preceding plan into a MIDI proposal.",
    "승인된 범위에서 앞의 계획을 MIDI 제안으로 만들어 주세요.",
);
pub const CONTINUE: Message = Message::new(
    "Include the last exchange on this connection",
    "이 연결의 직전 대화 포함",
);
pub const FOLLOW: Message = Message::new("Refine the selected proposal", "선택한 제안 다듬기");
pub const QUESTION: Message = Message::new("Your request", "내 요청");
pub const EXPLANATION: Message = Message::new("Model explanation", "모델 설명");
pub const MEASURED: Message = Message::new("Checked MIDI changes", "선택한 MIDI 변경 측정");
pub const MODE: Message = Message::new("Permission", "권한");
pub const REQUEST_SETTINGS: Message = Message::new("Request settings", "요청 설정");
pub const RETRY: Message = Message::new("Review retry…", "재시도 확인…");
pub const CHECKPOINT_LABEL: Message = Message::new("Before agent", "에이전트 실행 전");
pub const NEW_PIANO: Message = Message::new("New Foil Piano", "새 Foil Piano");
pub const NO_TRACK: Message = Message::new("Choose instrument track", "악기 트랙 선택");
pub const CHOOSE_TRACK: Message = Message::new("Choose track", "트랙 선택");
pub const USE_SELECTION: Message = Message::new("Use timeline selection", "타임라인 선택 사용");
pub const START: Message = Message::new("Start bar", "시작 마디");
pub const LENGTH: Message = Message::new("Length in bars", "마디 수");
pub const EXACT_START: Message = Message::new("Start pulse", "시작 펄스");
pub const EXACT_END: Message = Message::new("End pulse (exclusive)", "끝 펄스 (미포함)");
pub const TEMPO: Message = Message::new("Tempo (BPM)", "템포 (BPM)");
pub const KEY: Message = Message::new("Requested key (optional)", "요청 조성 (선택)");
pub const USD: Message = Message::new(
    "Request limit (USD, optional)",
    "요청 비용 한도 (USD, 선택)",
);
pub const LOCKS: Message = Message::new("Locks…", "잠금…");
pub const LOCK_TRACK: Message = Message::new("Lock target track", "대상 트랙 잠금");
pub const LOCK_CLIP: Message = Message::new("Lock selected clip", "선택한 클립 잠금");
pub const LOCK_EVENTS: Message = Message::new(
    "Lock selected piano-roll events",
    "피아노 롤에서 선택한 이벤트 잠금",
);
pub const PROTECT_LAST: Message = Message::new("Protect last note", "마지막 음 보호");
pub const NOTHING_LOCKED: Message = Message::new(
    "No notes start in this scope",
    "이 범위에서 시작하는 음이 없습니다",
);
pub const NO_SELECTION: Message = Message::new(
    "Select a MIDI clip, notes, or a time range first.",
    "먼저 MIDI 클립, 음 또는 시간 범위를 선택하세요.",
);
pub const CHANGE_SCOPE: Message = Message::new("Edit request", "요청 수정");
pub const NO_CONNECTION: Message = Message::new(
    "Choose a connection and model before preparing a request.",
    "요청을 준비하려면 연결과 모델을 선택하세요.",
);
pub const CHECKBOX_COST: Message = Message::new(
    "Allow this request without a USD limit",
    "이 요청을 USD 한도 없이 허용",
);
pub const DISCLOSURE: Message = Message::new(
    "Sent to this connection only after you press Send",
    "보내기를 눌러야 이 연결로 전송됩니다",
);
pub const NEVER_SENT: Message = Message::new(
    "No project names, paths, audio, credentials, or other branches are attached.",
    "프로젝트 이름, 경로, 오디오, 자격 증명 및 다른 브랜치는 첨부하지 않습니다.",
);
pub const WAIT_CHECKPOINT: Message = Message::new(
    "Saving the before-Agent recovery checkpoint",
    "에이전트 실행 전 복구 체크포인트 저장 중",
);
pub const WAIT_BRANCH: Message = Message::new("Saving the proposal branch", "제안 브랜치 저장 중");
pub const STALE: Message = Message::new(
    "The song changed. Compare with the current version before applying.",
    "곡이 변경되었습니다. 적용하기 전에 현재 버전과 다시 비교하세요.",
);
pub const SELECT_CHANGE: Message = Message::new(
    "Select at least one group to apply.",
    "적용할 그룹을 하나 이상 선택하세요.",
);
pub const HEAR_B: Message = Message::new(
    "Listen to B with this selection before applying.",
    "적용하기 전에 이 선택으로 B를 들어 보세요.",
);
pub const MASTER_MUTED: Message = Message::new(
    "Master is muted. Unmute Master before applying.",
    "마스터가 음소거되어 있습니다. 적용하기 전에 해제하세요.",
);
pub const TARGET_EXCLUDED: Message = Message::new(
    "A selected target is muted or excluded by solo. Restore its audio path or uncheck it.",
    "선택한 대상이 음소거되었거나 솔로에서 제외되었습니다. 오디오 경로를 복원하거나 선택을 해제하세요.",
);
pub const RECORDING: Message = Message::new(
    "Finish recording before comparing or applying.",
    "비교하거나 적용하기 전에 녹음을 마치세요.",
);
pub const WAIT_DOCUMENT: Message = Message::new(
    "Finish the current project operation before applying.",
    "적용하기 전에 현재 프로젝트 작업을 마치세요.",
);
pub const AUTH_CHANGED: Message = Message::new(
    "The connection or permission changed. Review a new request before applying.",
    "연결 또는 권한이 변경되었습니다. 적용하려면 새 요청을 검토하세요.",
);
pub const BRANCH_CHANGED: Message = Message::new(
    "Branch changed. Choose the current selection or a new instrument for the next request.",
    "브랜치가 변경되었습니다. 다음 요청에 현재 선택 범위나 새 악기를 지정하세요.",
);
pub const CONFLICT: Message = Message::new(
    "Resolve conflicts by excluding groups, starting a new request, or keeping the original proposal on a separate branch.",
    "그룹을 제외하거나 새 요청을 보내거나 원래 제안을 별도 브랜치에 보관해 충돌을 해결하세요.",
);
pub const INVALID_SCOPE: Message = Message::new(
    "Set a valid track, nonempty range, and request before sending.",
    "보내기 전에 유효한 트랙과 비어 있지 않은 범위 및 요청을 지정하세요.",
);
pub const INVALID_PROPOSAL: Message = Message::new(
    "The proposal did not pass MIDI validation. The working copy was not changed.",
    "제안이 MIDI 검증을 통과하지 못했습니다. 작업본은 변경되지 않았습니다.",
);
pub const UNKNOWN: Message = Message::new("Unknown", "알 수 없음");

pub fn mode(value: PermissionMode) -> Message {
    match value {
        PermissionMode::Ask => ASK,
        PermissionMode::Review => REVIEW,
        PermissionMode::Plan => PLAN,
        PermissionMode::Agent => AGENT,
    }
}

pub fn permissions(value: PermissionMode) -> Message {
    match value {
        PermissionMode::Ask | PermissionMode::Review => Message::new(
            "Read only · Cannot propose edits",
            "읽기 전용 · 편집 제안 불가",
        ),
        PermissionMode::Plan => Message::new(
            "Read only · Running a plan requires a new approval",
            "읽기 전용 · 계획 실행에는 별도 승인 필요",
        ),
        PermissionMode::Agent => Message::new(
            "Isolated MIDI proposals only · You decide what to apply",
            "격리된 MIDI 제안만 생성 · 적용할 변경은 직접 선택",
        ),
    }
}

pub fn state(value: State) -> Message {
    match value {
        State::Idle => Message::new("Ready", "준비됨"),
        State::AwaitingScope => Message::new("Confirm disclosure", "전송 범위 확인"),
        State::Running => Message::new("Waiting for the model", "모델 응답 대기 중"),
        State::Verifying => Message::new(
            "Validating scoped tool results",
            "승인 범위 내 도구 결과 검증 중",
        ),
        State::Review => Message::new("Proposal ready for review", "제안 검토 대기"),
        State::NeedsReview => Message::new("Needs review", "재검토 필요"),
        State::Applied => Message::new(
            "Selected changes applied · One Undo",
            "선택한 변경 적용됨 · 한 번에 실행 취소",
        ),
        State::Discarded => Message::new("Pending proposal discarded", "미적용 제안 폐기됨"),
        State::Stopped => Message::new("Request stopped", "요청 중지됨"),
        State::Failed => Message::new("Request failed", "요청 실패"),
    }
}

pub fn category(value: ContentCategory) -> Message {
    match value {
        ContentCategory::Request => Message::new(
            "Request text and the requested key",
            "요청 내용과 지정한 조성",
        ),
        ContentCategory::ContinuedMessages => Message::new(
            "One preceding exchange on the same connection",
            "같은 연결의 직전 대화 하나",
        ),
        ContentCategory::TempoMeterAndTargets => Message::new(
            "Tempo, time signature, range, anonymous target IDs and locks",
            "템포, 박자, 범위, 익명 대상 ID 및 잠금",
        ),
        ContentCategory::ScopedMidiAndMeasurements => Message::new(
            "Scoped MIDI events and numerical measurements when requested",
            "필요한 경우 승인 범위 내 MIDI 이벤트와 수치 측정값",
        ),
    }
}

pub fn tool(value: ToolName) -> Message {
    match value {
        ToolName::SessionSummary => Message::new("Read scope summary", "범위 요약 읽기"),
        ToolName::ReadMidi => Message::new("Read MIDI events", "MIDI 이벤트 읽기"),
        ToolName::MeasureRange => Message::new("Measure range locally", "구간 로컬 측정"),
        ToolName::CreateInstrumentClip => {
            Message::new("Propose new piano and clip", "새 피아노와 클립 제안")
        }
        ToolName::AddMidiClip => Message::new("Propose MIDI clip", "MIDI 클립 제안"),
        ToolName::EditMidi => Message::new("Propose MIDI event changes", "MIDI 이벤트 변경 제안"),
        ToolName::AskClarification => Message::new("Ask for clarification", "추가 설명 요청"),
        ToolName::SubmitPlan => Message::new("Present a plan", "계획 제시"),
    }
}

pub fn cost(locale: Locale, charge: Charge) -> String {
    match charge {
        Charge::Local => Message::new(
            "Local model · No provider charge",
            "로컬 모델 · 공급자 과금 없음",
        )
        .in_locale(locale)
        .into(),
        Charge::Subscription => Message::new(
            "Subscription usage · Cost not reported",
            "구독 사용량 · 비용 미공개",
        )
        .in_locale(locale)
        .into(),
        Charge::PotentiallyBillable(Some(usd)) => sentence!(
            locale,
            "Estimated upper bound per call: ${:.6}",
            "호출당 예상 최대 비용: ${:.6}",
            usd
        ),
        Charge::PotentiallyBillable(None) => Message::new(
            "May incur charges · Cost upper bound unknown",
            "과금 가능 · 최대 비용 미확정",
        )
        .in_locale(locale)
        .into(),
    }
}

pub fn limits(
    locale: Locale,
    calls: u8,
    seconds: u64,
    tokens: Option<u32>,
    limit: Option<f64>,
) -> String {
    let time = sentence!(
        locale,
        "Up to {} calls · {} s",
        "최대 {}회 호출 · {}초",
        calls,
        seconds
    );
    let output = tokens.map_or_else(
        || {
            Message::new("Output token limit unavailable", "출력 토큰 한도 설정 불가")
                .in_locale(locale)
                .into()
        },
        |tokens| {
            sentence!(
                locale,
                "{} output tokens per call",
                "호출당 출력 토큰 {}개",
                tokens
            )
        },
    );
    let usd = limit.map_or_else(
        || {
            Message::new("No USD limit", "USD 한도 없음")
                .in_locale(locale)
                .into()
        },
        |usd| sentence!(locale, "USD limit ${}", "USD 한도 ${}", usd),
    );
    format!("{time} · {output} · {usd}")
}

pub(crate) fn stream_progress(locale: Locale, progress: StreamProgress) -> String {
    let phase = match progress.phase {
        StreamPhase::Waiting => state(State::Running),
        StreamPhase::WaitingForKeychain => super::connections::KEYCHAIN_WAIT,
        StreamPhase::Reasoning => Message::new("Reasoning", "추론 중"),
        StreamPhase::ToolArguments => Message::new("Writing tool call", "도구 호출 작성 중"),
        StreamPhase::Text => Message::new("Writing reply", "답변 작성 중"),
    }
    .in_locale(locale);
    if let Some(tokens) = progress.output_tokens {
        sentence!(
            locale,
            "{} · {} output tokens",
            "{} · 출력 {}토큰",
            phase,
            tokens
        )
    } else if progress.output_bytes > 0 {
        sentence!(
            locale,
            "{} · {} bytes received",
            "{} · {}바이트 수신",
            phase,
            progress.output_bytes
        )
    } else {
        phase.to_owned()
    }
}

pub fn usage(locale: Locale, usage: UsageSummary) -> String {
    let number = |value: Option<u64>| {
        value.map_or_else(
            || UNKNOWN.in_locale(locale).into(),
            |value| value.to_string(),
        )
    };
    let cost = usage.reported_cost_usd.map_or_else(
        || UNKNOWN.in_locale(locale).into(),
        |usd| format!("${usd:.6}"),
    );
    let upper = usage.upper_cost_usd.map_or_else(
        || UNKNOWN.in_locale(locale).into(),
        |usd| format!("${usd:.6}"),
    );
    sentence!(
        locale,
        "{} calls · {} replies · {} in / {} out · Reported {} · Upper bound {}",
        "호출 {}회 · 응답 {}개 · 입력 {} / 출력 {} 토큰 · 보고 비용 {} · 상한 {}",
        usage.calls,
        usage.reported_replies,
        number(usage.input_tokens),
        number(usage.output_tokens),
        cost,
        upper
    )
}

pub fn scope(locale: Locale, target: &str, start: u64, end: u64, bpm: u16) -> String {
    sentence!(
        locale,
        "{} · Pulses [{}, {}) · 4/4 · {} BPM",
        "{} · 펄스 [{}, {}) · 4/4 · {} BPM",
        target,
        start,
        end,
        bpm
    )
}

pub fn key(locale: Locale, key: &str) -> String {
    sentence!(locale, "Requested musical key: {}", "요청한 조성: {}", key)
}

pub fn review_range(locale: Locale, first: u64, last: u64, start: u64, end: u64) -> String {
    sentence!(
        locale,
        "Bars {}–{} · Pulses [{}, {})",
        "{}–{}마디 · 펄스 [{}, {})",
        first,
        last,
        start,
        end
    )
}

pub fn authority(locale: Locale, branch: &str, revision: u64) -> String {
    sentence!(
        locale,
        "{} · Revision {}",
        "{} · 리비전 {}",
        branch,
        revision
    )
}

pub fn locked(locale: Locale, tracks: usize, clips: usize, events: usize) -> String {
    sentence!(
        locale,
        "Locked: {} tracks, {} clips, {} events",
        "잠금: 트랙 {}개, 클립 {}개, 이벤트 {}개",
        tracks,
        clips,
        events
    )
}

pub fn protected(locale: Locale, id: u64, pitch: &str, pulse: u64) -> String {
    sentence!(
        locale,
        "#{} · {} · pulse {}",
        "#{} · {} · 펄스 {}",
        id,
        pitch,
        pulse
    )
}

pub fn group(locale: Locale, group: u32) -> String {
    sentence!(locale, "Group {}", "그룹 {}", group)
}

pub fn current_vs_proposed(locale: Locale, current: &str, proposed: &str) -> String {
    sentence!(
        locale,
        "Current: {}\nProposed: {}",
        "현재: {}\n제안: {}",
        current,
        proposed
    )
}

pub fn note_stats(locale: Locale, count: usize, pitch: &str, velocity: &str) -> String {
    sentence!(
        locale,
        "{} notes · Pitch {} · Velocity {}",
        "음 {}개 · 음역 {} · 벨로시티 {}",
        count,
        pitch,
        velocity
    )
}

pub fn selected(locale: Locale, checked: usize, groups: usize) -> String {
    sentence!(
        locale,
        "{} of {} groups selected",
        "그룹 {}개 선택 / 전체 {}개",
        checked,
        groups
    )
}

pub fn error(error: Error) -> super::Notice {
    use super::Notice;
    match error {
        Error::Provider(error) => {
            Notice::formatted(move |locale| super::connections::diagnostic_in(&error, locale))
        }
        Error::NeedsReview => STALE.into(),
        Error::Unauthorized | Error::InvalidContinuation => AUTH_CHANGED.into(),
        Error::NoModel => NO_CONNECTION.into(),
        Error::ToolsUnsupported => super::connections::NO_ASSISTANT_TOOLS.into(),
        Error::InvalidScope | Error::InvalidLimits | Error::ConfirmationRequired => {
            INVALID_SCOPE.into()
        }
        Error::CostUndetermined => Message::new(
            "This connection has no verified cost bound. No call was sent under the USD limit.",
            "이 연결에는 검증된 최대 비용이 없습니다. USD 한도에 따라 호출을 보내지 않았습니다.",
        )
        .into(),
        Error::BudgetExceeded => Message::new(
            "The next call would exceed the USD limit.",
            "다음 호출은 USD 한도를 초과합니다.",
        )
        .into(),
        Error::CallLimit => Message::new(
            "The request reached its call limit.",
            "요청이 호출 한도에 도달했습니다.",
        )
        .into(),
        Error::CheckpointRequired => WAIT_CHECKPOINT.into(),
        Error::Tool(_) | Error::ReplyNotAllowed | Error::Host(_) => {
            Notice::detail(INVALID_PROPOSAL, error)
        }
        _ => Notice::detail(state(State::Failed), error),
    }
}
