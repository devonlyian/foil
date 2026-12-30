use foil_ai::{
    coordinator::{Charge, ContentCategory, Error, HostError, State, UsageSummary},
    provider::{StreamPhase, StreamProgress},
    tools::{PermissionMode, ToolName},
};

use foil_project::{
    review::proposal::MixEdit,
    session::{
        Channel, ChannelId, Param,
        effects::{
            BuiltInEffect,
            eq::{self, EqBand},
        },
    },
};

use super::{Locale, Message, adjustment, catalog, sentence};
use crate::adjustment::readout_text;

catalog! { "assistant":
    pub const STOP = "Stop", "중지";
    pub const APPLY = "Apply selected", "선택 적용";
    pub const DISCARD = "Discard", "폐기";
    pub const KEEP = "Keep as branch…", "브랜치로 보관…";
    pub const KEEP_CONFIRM = "Keep selected on branch", "선택한 변경을 브랜치에 보관";
    pub const BRANCH_NAME = "Branch name", "브랜치 이름";
    pub const BRANCH_KEPT = "Selected changes saved on a separate branch", "선택한 변경을 별도 브랜치에 저장했습니다";
    pub const RECOMPARE = "Compare with current version", "현재 버전과 다시 비교";
    pub const SHOW_COMPARISON = "Show proposal comparison", "제안 비교 표시";
    pub const NEW_REQUEST = "New request on current version", "현재 버전에서 새 요청";
    pub const EXCLUDE = "Exclude group", "그룹 제외";
    pub const RUN_PLAN = "Run plan…", "계획 실행…";
    pub const FOLLOW = "Refine the selected proposal", "선택한 제안 다듬기";
    pub const QUESTION = "Your request", "내 요청";
    pub const EXPLANATION = "Model explanation", "모델 설명";
    pub const MEASURED = "Checked MIDI changes", "선택한 MIDI 변경 측정";
    pub const REQUEST_SETTINGS = "Request settings", "요청 설정";
    pub const RETRY = "Review retry…", "재시도 확인…";
    pub const CHECKPOINT_LABEL = "Before agent", "에이전트 실행 전";
    pub const NEW_PIANO = "New Foil Piano", "새 Foil Piano";
    pub const WHOLE_MIX = "Whole mix", "전체 믹스";
    pub const NO_TRACK = "Choose instrument track", "악기 트랙 선택";
    pub const CHOOSE_TRACK = "Choose track", "트랙 선택";
    pub const USE_SELECTION = "Use timeline selection", "타임라인 선택 사용";
    pub const START = "Start bar", "시작 마디";
    pub const LENGTH = "Length in bars", "마디 수";
    pub const EXACT_START = "Start pulse", "시작 펄스";
    pub const EXACT_END = "End pulse (exclusive)", "끝 펄스 (미포함)";
    pub const TEMPO = "Tempo (BPM)", "템포 (BPM)";
    pub const KEY = "Requested key (optional)", "요청 조성 (선택)";
    pub const USD = "Request limit (USD, optional)", "요청 비용 한도 (USD, 선택)";
    pub const LOCKS = "Locks…", "잠금…";
    pub const LOCK_TRACK = "Lock target track", "대상 트랙 잠금";
    pub const LOCK_CLIP = "Lock selected clip", "선택한 클립 잠금";
    pub const LOCK_EVENTS = "Lock selected piano-roll events", "피아노 롤에서 선택한 이벤트 잠금";
    pub const PROTECT_LAST = "Protect last note", "마지막 음 보호";
    pub const NOTHING_LOCKED = "No notes start in this scope", "이 범위에서 시작하는 음이 없습니다";
    pub const NO_SELECTION =
        "Select a MIDI clip, notes, or a time range first.",
        "먼저 MIDI 클립, 음 또는 시간 범위를 선택하세요.";
    pub const CHANGE_SCOPE = "Edit request", "요청 수정";
    pub const NO_CONNECTION =
        "Choose a connection and model before preparing a request.",
        "요청을 준비하려면 연결과 모델을 선택하세요.";
    pub const WAIT_CHECKPOINT =
        "Saving the before-Agent recovery checkpoint",
        "에이전트 실행 전 복구 체크포인트 저장 중";
    pub const WAIT_BRANCH = "Saving the proposal branch", "제안 브랜치 저장 중";
    pub const STALE =
        "The song changed. Compare with the current version before applying.",
        "곡이 변경되었습니다. 적용하기 전에 현재 버전과 다시 비교하세요.";
    pub const SELECT_CHANGE = "Select at least one group to apply.", "적용할 그룹을 하나 이상 선택하세요.";
    pub const HEAR_B =
        "Listen to B with this selection before applying.",
        "적용하기 전에 이 선택으로 B를 들어 보세요.";
    pub const MASTER_MUTED =
        "Master is muted. Unmute Master before applying.",
        "마스터가 음소거되어 있습니다. 적용하기 전에 해제하세요.";
    pub const TARGET_EXCLUDED =
        "A selected target is muted or excluded by solo. Restore its audio path or uncheck it.",
        "선택한 대상이 음소거되었거나 솔로에서 제외되었습니다. 오디오 경로를 복원하거나 선택을 해제하세요.";
    pub const EXTENSION_REVIEW =
        "Finish the current review first.",
        "진행 중인 검토를 먼저 마치세요.";
    pub const RECORDING =
        "Finish recording before comparing or applying.",
        "비교하거나 적용하기 전에 녹음을 마치세요.";
    pub const WAIT_DOCUMENT =
        "Finish the current project operation before applying.",
        "적용하기 전에 현재 프로젝트 작업을 마치세요.";
    pub const BRANCH_CHANGED =
        "Branch changed. Choose the current selection or a new instrument for the next request.",
        "브랜치가 변경되었습니다. 다음 요청에 현재 선택 범위나 새 악기를 지정하세요.";
    pub const CONFLICT =
        "Resolve conflicts by excluding groups, starting a new request, or keeping the original proposal on a separate branch.",
        "그룹을 제외하거나 새 요청을 보내거나 원래 제안을 별도 브랜치에 보관해 충돌을 해결하세요.";
    pub const INVALID_SCOPE =
        "Set a valid track, nonempty range, and request before sending.",
        "보내기 전에 유효한 트랙과 비어 있지 않은 범위 및 요청을 지정하세요.";
    pub const INVALID_PROPOSAL =
        "The proposal did not pass validation. The working copy was not changed.",
        "제안이 검증을 통과하지 못했습니다. 작업본은 변경되지 않았습니다.";
    pub const REMEASURED = "Measured before → after", "측정값 전 → 후";
    const REMEASURING = "Measuring the proposal… {percent}%", "제안을 재는 중… {percent}%";
    pub const REMEASURE_FAILED = "Could not measure the proposal.", "제안을 재지 못했습니다.";
    pub const NO_DIFFERENCE =
        "No measurable difference in this range.",
        "이 구간에서 잴 수 있는 차이가 없습니다.";
    pub const MASKED_ESTIMATE = "Masked (estimate)", "가려짐(추정)";
    pub const WHOLE_SONG =
        "Gain, pan and EQ apply to the whole song.",
        "게인, 팬, EQ는 곡 전체에 적용됩니다.";
    const READ_FAILED =
        "Could not read what the model asked for.",
        "모델이 요청한 정보를 읽지 못했습니다.";
    pub const UNKNOWN = "Unknown", "알 수 없음";
    const STATE_IDLE = "Ready", "준비됨";
    const STATE_RUNNING = "Waiting for the model", "모델 응답 대기 중";
    const STATE_VERIFYING = "Validating scoped tool results", "승인 범위 내 도구 결과 검증 중";
    const STATE_REVIEW = "Proposal ready for review", "제안 검토 대기";
    const STATE_NEEDS_REVIEW = "Needs review", "재검토 필요";
    const STATE_APPLIED = "Selected changes applied · One Undo", "선택한 변경 적용됨 · 한 번에 실행 취소";
    const STATE_DISCARDED = "Pending proposal discarded", "미적용 제안 폐기됨";
    const STATE_STOPPED = "Request stopped", "요청 중지됨";
    const STATE_FAILED = "Request failed", "요청 실패";
    const TOOL_SESSION_SUMMARY = "Read scope summary", "범위 요약 읽기";
    const TOOL_READ_MIDI = "Read MIDI events", "MIDI 이벤트 읽기";
    const TOOL_MEASURE_RANGE = "Measure range locally", "구간 로컬 측정";
    const TOOL_READ_MIXER = "Read mixer", "믹서 읽기";
    const TOOL_ANALYZE_MIX = "Analyze mix locally", "믹스 로컬 분석";
    const TOOL_CREATE_INSTRUMENT_CLIP = "Propose new piano and clip", "새 피아노와 클립 제안";
    const TOOL_ADD_MIDI_CLIP = "Propose MIDI clip", "MIDI 클립 제안";
    const TOOL_EDIT_MIDI = "Propose MIDI event changes", "MIDI 이벤트 변경 제안";
    const TOOL_SET_GAIN = "Propose gain", "게인 제안";
    const TOOL_SET_PAN = "Propose pan", "팬 제안";
    const TOOL_EDIT_EQ = "Propose EQ", "EQ 제안";
    const TOOL_ASK_CLARIFICATION = "Ask for clarification", "추가 설명 요청";
    const TOOL_SUBMIT_PLAN = "Present a plan", "계획 제시";
    const PHASE_REASONING = "Reasoning", "추론 중";
    const PHASE_TOOL_CALL = "Writing tool call", "도구 호출 작성 중";
    const PHASE_REPLY = "Writing reply", "답변 작성 중";
    const BUDGET_EXCEEDED = "The next call would exceed the USD limit.", "다음 호출은 USD 한도를 초과합니다.";
    const CALL_LIMIT = "The request reached its call limit.", "요청이 호출 한도에 도달했습니다.";
    const OUTPUT_TOKENS = "{phase} · {tokens} output tokens", "{phase} · 출력 {tokens}토큰";
    const BYTES_RECEIVED = "{phase} · {bytes} bytes received", "{phase} · {bytes}바이트 수신";
    const USAGE =
        "{calls} calls · {replies} replies · {input} in / {output} out · Reported {cost} · Upper bound {upper}",
        "호출 {calls}회 · 응답 {replies}개 · 입력 {input} / 출력 {output} 토큰 · 보고 비용 {cost} · 상한 {upper}";
    const SCOPE =
        "{target} · Pulses [{start}, {end}) · {meter} · {bpm} BPM",
        "{target} · 펄스 [{start}, {end}) · {meter} · {bpm} BPM";
    const REQUESTED_KEY = "Requested musical key: {key}", "요청한 조성: {key}";
    const REVIEW_RANGE =
        "Bars {first}–{last} · Pulses [{start}, {end})",
        "{first}–{last}마디 · 펄스 [{start}, {end})";
    const REVISION = "{branch} · Revision {revision}", "{branch} · 리비전 {revision}";
    const LOCKED =
        "Locked: {tracks} tracks, {clips} clips, {events} events",
        "잠금: 트랙 {tracks}개, 클립 {clips}개, 이벤트 {events}개";
    const PROTECTED_NOTE = "#{id} · {pitch} · pulse {pulse}", "#{id} · {pitch} · 펄스 {pulse}";
    const GROUP = "Group {group}", "그룹 {group}";
    const CURRENT_VS_PROPOSED =
        "Current: {current}\nProposed: {proposed}",
        "현재: {current}\n제안: {proposed}";
    const NOTE_STATS =
        "{count} notes · Pitch {pitch} · Velocity {velocity}",
        "음 {count}개 · 음역 {pitch} · 벨로시티 {velocity}";
    const GROUPS_SELECTED =
        "{checked} of {groups} groups selected",
        "그룹 {checked}개 선택 / 전체 {groups}개";
}

// Sent to the model, so a pack must not change it.
pub const RUN_PLAN_PROMPT: Message = Message::new(
    "Use the approved scope to turn the preceding plan into a proposal.",
    "승인된 범위에서 앞의 계획을 제안으로 만들어 주세요.",
);
const COST_UNDETERMINED: Message = Message::new(
    "This connection has no verified cost bound. No call was sent under the USD limit.",
    "이 연결에는 검증된 최대 비용이 없습니다. USD 한도에 따라 호출을 보내지 않았습니다.",
);

pub const ASK: Message = Message::new("Ask", "질문");
pub const REVIEW: Message = Message::new("Review", "검토");
pub const PLAN: Message = Message::new("Plan", "계획");
pub const AGENT: Message = Message::new("Agent", "에이전트");
pub const SEND: Message = Message::new("Send", "보내기");
pub const REVIEW_SEND: Message = Message::new("Review what will be sent", "전송 내용 확인");
pub const CONTINUE: Message = Message::new(
    "Include the last exchange on this connection",
    "이 연결의 직전 대화 포함",
);
pub const MODE: Message = Message::new("Permission", "권한");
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
pub const TIMING_TRUNCATED: Message = Message::new(
    "Only the first 128 tempo and 128 meter segments of this range are sent, and the model is told that some are missing. Choose a narrower range to send all of them.",
    "이 범위의 템포와 박자 구간은 각각 처음 128개만 전송되며, 누락이 있다고 모델에 알립니다. 모두 보내려면 범위를 좁히세요.",
);
pub const AUTH_CHANGED: Message = Message::new(
    "The connection or permission changed. Review a new request before applying.",
    "연결 또는 권한이 변경되었습니다. 적용하려면 새 요청을 검토하세요.",
);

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
            "Isolated proposals only · You decide what to apply",
            "격리된 제안만 생성 · 적용할 변경은 직접 선택",
        ),
    }
}

pub fn state(value: State) -> Message {
    match value {
        State::Idle => STATE_IDLE,
        State::AwaitingScope => Message::new("Confirm disclosure", "전송 범위 확인"),
        State::Running => STATE_RUNNING,
        State::Verifying => STATE_VERIFYING,
        State::Review => STATE_REVIEW,
        State::NeedsReview => STATE_NEEDS_REVIEW,
        State::Applied => STATE_APPLIED,
        State::Discarded => STATE_DISCARDED,
        State::Stopped => STATE_STOPPED,
        State::Failed => STATE_FAILED,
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
        ContentCategory::TempoMeterAndRange => {
            Message::new("Tempo, time signature and range", "템포, 박자, 범위")
        }
        ContentCategory::MixerAndAnalysis => Message::new(
            "Channel names, mixer and effect settings, and analysis figures when requested",
            "필요한 경우 채널 이름, 믹서와 이펙트 값, 분석 수치",
        ),
    }
}

pub fn tool(value: ToolName) -> Message {
    match value {
        ToolName::SessionSummary => TOOL_SESSION_SUMMARY,
        ToolName::ReadMidi => TOOL_READ_MIDI,
        ToolName::MeasureRange => TOOL_MEASURE_RANGE,
        ToolName::ReadMixer => TOOL_READ_MIXER,
        ToolName::AnalyzeMix => TOOL_ANALYZE_MIX,
        ToolName::CreateInstrumentClip => TOOL_CREATE_INSTRUMENT_CLIP,
        ToolName::AddMidiClip => TOOL_ADD_MIDI_CLIP,
        ToolName::EditMidi => TOOL_EDIT_MIDI,
        ToolName::SetGain => TOOL_SET_GAIN,
        ToolName::SetPan => TOOL_SET_PAN,
        ToolName::EditEq => TOOL_EDIT_EQ,
        ToolName::AskClarification => TOOL_ASK_CLARIFICATION,
        ToolName::SubmitPlan => TOOL_SUBMIT_PLAN,
    }
}

pub fn remeasuring(locale: Locale, done_frames: u64, total_frames: u64) -> String {
    let percent = done_frames * 100 / total_frames.max(1);
    sentence!(locale, REMEASURING, percent)
}

pub fn channel_name(locale: Locale, channels: &[Channel], id: ChannelId) -> &str {
    match id {
        ChannelId::Master => super::mixer::MASTER.in_locale(locale),
        ChannelId::Mastering => super::mastering::MASTERING.in_locale(locale),
        _ => channels
            .iter()
            .find(|channel| channel.id() == id)
            .map_or("", Channel::name),
    }
}

/// One value that a proposal changes in the mix, as `Vocal · Gain 0.0 dB → −2.0 dB`.
pub fn mix_edit(locale: Locale, channels: &[Channel], edit: &MixEdit) -> String {
    let name = |id| channel_name(locale, channels, id);
    match *edit {
        MixEdit::Level {
            param,
            before,
            after,
        } => {
            let (channel, control) = match param {
                Param::Gain(channel) => (name(channel), adjustment::GAIN),
                Param::Pan(channel) => (name(channel), adjustment::PAN),
                _ => unreachable!("a proposal sets only gains and pans"),
            };
            let [before, after] = [before, after].map(|value| readout_text(param, value, true));
            let control = adjustment::parameter(channel, control.in_locale(locale));
            format!("{control} {before} → {after}")
        }
        MixEdit::EqBand {
            channel,
            before,
            after,
            ..
        } => {
            let device = adjustment::parameter(name(channel), BuiltInEffect::Equalizer.name());
            let after = eq_band(locale, &after);
            before.map_or_else(
                || format!("{device} · {after}"),
                |before| format!("{device} · {} → {after}", eq_band(locale, &before)),
            )
        }
    }
}

/// A band as `Bell 3.2 kHz, −2.5 dB, Q 1`.
fn eq_band(locale: Locale, band: &EqBand) -> String {
    let value = |item, value| {
        eq::band_parameter(0, item)
            .map(|parameter| adjustment::effect_value(parameter, value, true))
            .unwrap_or_default()
    };
    let shape = super::effects::SHAPES[band.shape.value() as usize].in_locale(locale);
    let gain = if band.shape.has_gain() {
        format!(", {}", value(eq::GAIN, band.gain_db))
    } else {
        String::new()
    };
    format!(
        "{shape} {}{gain}, Q {}",
        value(eq::FREQUENCY, band.frequency_hz),
        value(eq::Q, band.q)
    )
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
        StreamPhase::Reasoning => PHASE_REASONING,
        StreamPhase::ToolArguments => PHASE_TOOL_CALL,
        StreamPhase::Text => PHASE_REPLY,
    }
    .in_locale(locale);
    if let Some(tokens) = progress.output_tokens {
        sentence!(locale, OUTPUT_TOKENS, phase, tokens)
    } else if progress.output_bytes > 0 {
        sentence!(locale, BYTES_RECEIVED, phase, bytes = progress.output_bytes)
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
        USAGE,
        calls = usage.calls,
        replies = usage.reported_replies,
        input = number(usage.input_tokens),
        output = number(usage.output_tokens),
        cost,
        upper
    )
}

pub fn scope(
    locale: Locale,
    target: &str,
    start: u64,
    end: u64,
    [numerator, denominator]: [u8; 2],
    bpm: f64,
) -> String {
    let meter = format!("{numerator}/{denominator}");
    // Three decimals at most, without trailing zeros.
    let bpm = (bpm * 1000.).round() / 1000.;
    sentence!(locale, SCOPE, target, start, end, meter, bpm)
}

pub fn key(locale: Locale, key: &str) -> String {
    sentence!(locale, REQUESTED_KEY, key)
}

pub fn review_range(locale: Locale, first: u64, last: u64, start: u64, end: u64) -> String {
    sentence!(locale, REVIEW_RANGE, first, last, start, end)
}

pub fn authority(locale: Locale, branch: &str, revision: u64) -> String {
    sentence!(locale, REVISION, branch, revision)
}

pub fn locked(locale: Locale, tracks: usize, clips: usize, events: usize) -> String {
    sentence!(locale, LOCKED, tracks, clips, events)
}

pub fn protected(locale: Locale, id: u64, pitch: &str, pulse: u64) -> String {
    sentence!(locale, PROTECTED_NOTE, id, pitch, pulse)
}

pub fn group(locale: Locale, group: u32) -> String {
    sentence!(locale, GROUP, group)
}

pub fn current_vs_proposed(locale: Locale, current: &str, proposed: &str) -> String {
    sentence!(locale, CURRENT_VS_PROPOSED, current, proposed)
}

pub fn note_stats(locale: Locale, count: usize, pitch: &str, velocity: &str) -> String {
    sentence!(locale, NOTE_STATS, count, pitch, velocity)
}

pub fn selected(locale: Locale, checked: usize, groups: usize) -> String {
    sentence!(locale, GROUPS_SELECTED, checked, groups)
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
        Error::CostUndetermined => COST_UNDETERMINED.into(),
        Error::BudgetExceeded => BUDGET_EXCEEDED.into(),
        Error::CallLimit => CALL_LIMIT.into(),
        Error::CheckpointRequired => WAIT_CHECKPOINT.into(),
        Error::Host(HostError::Unavailable) => Notice::detail(READ_FAILED, error),
        Error::Tool(_) | Error::ReplyNotAllowed | Error::Host(_) => {
            Notice::detail(INVALID_PROPOSAL, error)
        }
        _ => Notice::detail(state(State::Failed), error),
    }
}
