use foil_audio::AuditionError;
use foil_project::{
    review::music::{
        CcProperty, ChangeSide, ChannelProperty, ClipProperty, ClipSource, MusicChangeKey,
        MusicChangeKind, MusicValue, NoteProperty, TakeProperty,
    },
    session::{
        Param, Session, TakeKind,
        automation::Interpolation,
        versions::{PassagePlacement, SongSnapshot},
    },
    time::{MIDI_PPQ, TempoMap, Time},
};
use std::ops::Range;

use crate::messages::{self, Locale, Message, Notice, sentence};

pub(super) const COMPARE: Message = Message::new("Compare", "비교");
pub(super) const CHECKPOINT: Message = Message::new("Compare checkpoint", "체크포인트 비교");
pub(super) const TRACK: Message = Message::new("Track", "트랙");
pub(super) const LISTEN: Message = Message::new("Listen", "듣기");
pub(super) const CONTEXT: Message = Message::new("Context", "전체 믹스");
pub(super) const LOOP_HINT: Message = Message::new(
    "Stop listening to change the audition loop.",
    "청취를 멈춘 뒤 반복 여부를 바꿀 수 있습니다.",
);
pub(super) const SOLO: Message = Message::new("Solo track", "트랙만 듣기");
pub(super) const HISTORY_CHECKS: Message = Message::new(
    "Check the changes to restore from A. B plays the current working mix.",
    "A에서 복원할 변경을 선택하세요. B는 현재 작업본 믹스를 재생합니다.",
);
pub(super) const PREVIEW_CHECKS: Message = Message::new(
    "A plays the current working mix. B adds the checked changes.",
    "A는 현재 작업본, B는 선택한 변경을 복원한 결과입니다.",
);
pub(super) const PREVIEW_RESTORE: Message = Message::new("Hear result", "복원 결과 듣기");
pub(super) const PREVIEW_BLOCKED: Message = Message::new(
    "These changes can’t be restored alone. Choose Restore selected… to see what they need.",
    "이 변경만 복원할 수 없습니다. ‘선택한 변경 복원…’에서 함께 필요한 변경을 확인하세요.",
);
pub(super) const RESTORE_CHANGES: Message = Message::new("Restore selected…", "선택한 변경 복원…");
pub(super) const RESTORE_CHANGES_TITLE: Message =
    Message::new("Restore the selected changes?", "선택한 변경을 복원할까요?");
pub(super) const FILTER_CHANGES: Message = Message::new("Filter changes", "변경 필터");
pub(super) const NO_MATCHES: Message =
    Message::new("No matching changes.", "일치하는 변경이 없습니다.");
pub(super) const MERGE: Message = Message::new("Merge", "병합");
pub(super) const MERGE_MENU: Message = Message::new("Merge…", "병합…");
pub(super) const NO_CONFLICTS: Message = Message::new("No conflicts.", "충돌이 없습니다.");
pub(super) const NO_INCOMING: Message = Message::new(
    "No changes come in without a conflict.",
    "충돌 없이 들어올 변경이 없습니다.",
);
pub(super) const KEEP_CURRENT: Message = Message::new("Keep current", "현재 것 유지");
pub(super) const USE_INCOMING: Message = Message::new("Use incoming", "가져올 것 사용");
pub(super) const KEEP_BOTH: Message = Message::new("Keep both", "둘 다 유지");
pub(super) const KEEP_BOTH_HINT: Message = Message::new(
    "Adds the incoming clips on a new track.",
    "가져올 클립을 새 트랙에 추가합니다.",
);
pub(super) const NOTHING_TO_MERGE: Message =
    Message::new("Nothing to merge.", "병합할 변경이 없습니다.");
pub(super) const ONE_UNDO: Message = Message::new(
    "One Undo reverses the merge.",
    "실행 취소 한 번으로 되돌릴 수 있습니다.",
);
pub(super) const PICK_ALL: Message = Message::new("Select all", "모두 선택");
pub(super) const CLEAR_PICKS: Message = Message::new("Clear selection", "선택 해제");
pub(super) const PICK_SHOWN: Message = Message::new("Select shown", "표시된 항목 선택");
pub(super) const CLEAR_SHOWN: Message = Message::new("Clear shown", "표시된 항목 해제");
pub(super) const BLOCKED: Message =
    Message::new("Can’t restore these alone", "이 변경만 복원할 수 없음");
pub(super) const NEEDED: Message = Message::new("Also needed", "함께 필요한 변경");
pub(super) const UNCHECK: Message = Message::new(
    "Cancel and uncheck the affected changes to continue.",
    "계속하려면 취소한 뒤 해당 변경을 선택 해제하세요.",
);
pub(super) const NO_EFFECT: Message = Message::new(
    "The song already matches. Nothing was changed.",
    "곡이 이미 일치합니다. 바뀐 내용이 없습니다.",
);
pub(super) const BRING_BARS: Message = Message::new("Bring bars…", "마디 가져오기…");
pub(super) const PASSAGE_TITLE: Message =
    Message::new("Bring bars from this version", "이 버전에서 마디 가져오기");
pub(super) const BRING: Message = Message::new("Replace bars", "마디 바꾸기");
pub(super) const FROM_BAR: Message = Message::new("From bar", "시작 마디");
pub(super) const THROUGH_BAR: Message = Message::new("Through bar", "끝 마디");
pub(super) const PLACE_AT_BAR: Message = Message::new("Place at bar", "놓을 마디");
pub(super) const SAME_BAR: Message = Message::new("Same", "같은 위치");
pub(super) const PASSAGE_TRACKS: Message = Message::new("Tracks", "트랙");
pub(super) const PASSAGE_AUTOMATION: Message =
    Message::new("Volume and pan automation", "볼륨·팬 자동화 포함");
pub(super) const NO_TRACKS: Message =
    Message::new("Choose at least one track.", "트랙을 하나 이상 선택하세요.");
pub(super) const NO_SHARED_TRACKS: Message = Message::new(
    "The two versions share no tracks.",
    "두 버전에 공통으로 있는 트랙이 없습니다.",
);
pub(super) const INVALID_BAR: Message = Message::new(
    "Enter bar numbers from 1.",
    "1 이상의 마디 번호를 입력하세요.",
);
pub(super) const REVERSED_BARS: Message = Message::new(
    "The last bar comes before the first.",
    "끝 마디가 시작 마디보다 앞에 있습니다.",
);
pub(super) const TAKE_ALIGNMENT: Message = Message::new(
    "A take’s position and source change together.",
    "테이크의 위치와 소스는 함께 바뀌어야 합니다.",
);
pub(super) const NEEDS_TAKE: Message = Message::new(
    "A clip needs a take that isn’t selected.",
    "선택하지 않은 테이크를 사용하는 클립이 있습니다.",
);
pub(super) const RELINKED: Message = Message::new(
    "The audio file was relinked, so its earlier link can’t be restored.",
    "오디오 파일이 다시 연결되어 이전 연결을 복원할 수 없습니다.",
);
pub(super) const TRACK_LIMIT: Message = Message::new(
    "The song would have too many tracks.",
    "트랙 수가 한도를 넘습니다.",
);
pub(super) const RETURN_LIMIT: Message = Message::new(
    "The song would have too many FX returns.",
    "FX 리턴 수가 한도를 넘습니다.",
);
pub(super) const TIME_LIMIT: Message = Message::new(
    "Some music would move past the longest supported song.",
    "일부 음악이 지원하는 곡 길이를 벗어납니다.",
);

pub(super) fn shown(locale: Locale, selection: &str, count: usize) -> String {
    sentence!(
        locale,
        "{selection} · {count} shown",
        "{selection} · {count}개 표시"
    )
}

pub(super) fn shown_count(locale: Locale, count: usize) -> String {
    sentence!(locale, "{count} shown", "{count}개 표시")
}

pub(super) fn conflicts(locale: Locale, count: usize) -> String {
    sentence!(locale, "Conflicts · {count}", "충돌 · {count}")
}

pub(super) fn incoming(locale: Locale, count: usize) -> String {
    sentence!(locale, "Incoming · {count}", "들어올 변경 · {count}")
}

pub(super) fn undecided(locale: Locale, count: usize) -> String {
    let conflicts = if count == 1 { "conflict" } else { "conflicts" };
    sentence!(
        locale,
        "Decide {count} {conflicts} to merge.",
        "충돌 {count}개를 결정하면 병합할 수 있습니다."
    )
}

pub(super) fn merge_into(locale: Locale, branch: &str) -> String {
    sentence!(locale, "Merge into {branch}", "{branch}에 병합")
}

pub(super) fn merge_hint(locale: Locale, current: &str, other: &str) -> String {
    sentence!(
        locale,
        "A plays {current}. B adds “{other}”; undecided conflicts keep the current version.",
        "A는 {current}, B는 ‘{other}’를 병합한 결과입니다. 정하지 않은 충돌은 현재 것을 유지합니다."
    )
}

/// Names a group by its most telling row.
pub(super) fn with_count(locale: Locale, title: String, count: usize) -> String {
    if count < 2 {
        return title;
    }
    sentence!(
        locale,
        "{title} · {count} changes",
        "{title} · 변경 {count}개"
    )
}

pub(super) fn restored(locale: Locale, branch: &str, count: usize) -> String {
    let changes = if count == 1 { "change" } else { "changes" };
    sentence!(
        locale,
        "{branch} + {count} {changes}",
        "{branch} + 변경 {count}개"
    )
}

pub(super) fn passage_scope(locale: Locale, source: &str, branch: &str) -> String {
    sentence!(
        locale,
        "Replace bars in “{branch}” with bars from “{source}”. Other tracks stay, and one Undo reverses it.",
        "‘{branch}’의 마디를 ‘{source}’의 마디로 바꿉니다. 다른 트랙은 그대로 두며, 실행 취소 한 번으로 되돌립니다."
    )
}

/// Both ranges as bars and elapsed time, each at its own tempo.
pub(super) fn placement(
    locale: Locale,
    source: &SongSnapshot,
    working: &Session,
    placement: &PassagePlacement,
) -> Vec<String> {
    let bar = MIDI_PPQ * u64::from(TempoMap::BEATS_PER_BAR);
    let line = |label: Message, time: &Range<Time>, tempo: &TempoMap| {
        // Both ends come from whole bars, so a pulse lookup recovers them exactly.
        let edge = |time| tempo.pulse_at(time).unwrap_or_default() / bar;
        let (first, last) = (edge(time.start) + 1, edge(time.end));
        let clock = messages::mixer::elapsed;
        let (start, end, bpm) = (clock(time.start), clock(time.end), tempo.bpm());
        let label = label.in_locale(locale);
        let bars = if first == last {
            sentence!(locale, "bar {first}", "{first}마디")
        } else {
            sentence!(locale, "bars {first}–{last}", "{first}–{last}마디")
        };
        format!("{label}: {bars} · {start}–{end} · {bpm} BPM")
    };
    vec![
        line(
            Message::new("From", "원본"),
            &placement.source,
            source.tempo(),
        ),
        line(
            Message::new("To", "대상"),
            &placement.target,
            working.tempo(),
        ),
    ]
}

/// Where audio ends if that is not the end of the replaced bars.
pub(super) fn audio_end(
    locale: Locale,
    tempo: &TempoMap,
    placement: &PassagePlacement,
) -> Option<String> {
    let (audio, bars) = (
        placement.audio_end.seconds(),
        placement.target.end.seconds(),
    );
    let seconds = format!("{:.2}", (audio - bars).abs());
    if seconds == "0.00" {
        return None;
    }
    let position = position(placement.audio_end, tempo);
    Some(if audio < bars {
        sentence!(
            locale,
            "Audio keeps its length: it ends at {position}, {seconds} s before the bars do.",
            "오디오는 원래 길이를 유지해 마디 끝보다 {seconds}초 이른 {position}에서 끝납니다."
        )
    } else {
        sentence!(
            locale,
            "Audio keeps its length: it ends at {position}, {seconds} s after the bars, and replaces audio there.",
            "오디오는 원래 길이를 유지해 마디 끝보다 {seconds}초 늦은 {position}에서 끝나며, 그 구간의 오디오도 바꿉니다."
        )
    })
}

/// The effect of taking a change back from A.
pub(super) const fn reversed(kind: MusicChangeKind) -> MusicChangeKind {
    match kind {
        MusicChangeKind::Added => MusicChangeKind::Removed,
        MusicChangeKind::Removed => MusicChangeKind::Added,
        MusicChangeKind::Changed => MusicChangeKind::Changed,
    }
}

pub(super) fn restore_scope(locale: Locale, source: &str, branch: &str) -> String {
    sentence!(
        locale,
        "Bring these changes from “{source}” into “{branch}”. Everything else stays, and one Undo reverses them all.",
        "‘{source}’의 아래 변경을 ‘{branch}’로 가져옵니다. 나머지는 그대로 두며, 실행 취소 한 번으로 모두 되돌립니다."
    )
}

pub(super) fn change_group(
    locale: Locale,
    kind: MusicChangeKind,
    property: Message,
    track: Option<&str>,
    count: usize,
) -> String {
    // The comparison runs from A to the working copy; restoring runs the other way.
    let action = match kind {
        MusicChangeKind::Added => Message::new("Remove", "제거"),
        MusicChangeKind::Removed => Message::new("Bring back", "되살리기"),
        MusicChangeKind::Changed => Message::new("Change back", "되돌리기"),
    }
    .in_locale(locale);
    let mut line = format!("{action} · {}", property.in_locale(locale));
    if let Some(track) = track {
        line.push_str(" · ");
        line.push_str(track);
    }
    if count > 1 {
        line.push_str(&format!(" × {count}"));
    }
    line
}

pub(super) fn include(locale: Locale, count: usize) -> String {
    if count == 1 {
        return Message::new("Include 1 more change", "변경 1개 더 포함")
            .in_locale(locale)
            .into();
    }
    sentence!(
        locale,
        "Include {count} more changes",
        "변경 {count}개 더 포함"
    )
}

pub(super) fn without_clips(locale: Locale, track: &str, count: usize) -> String {
    let clips = if count == 1 { "clip" } else { "clips" };
    sentence!(
        locale,
        "“{track}” returns without {count} {clips} you didn’t select.",
        "‘{track}’ 트랙은 선택하지 않은 클립 {count}개 없이 복원됩니다."
    )
}

pub(super) fn needs_track(locale: Locale, track: &str) -> String {
    sentence!(
        locale,
        "Clips or takes need the track “{track}”.",
        "‘{track}’ 트랙이 필요한 클립이나 테이크가 있습니다."
    )
}

pub(super) fn needs_return(locale: Locale, track: &str) -> String {
    sentence!(
        locale,
        "Sends need the FX return “{track}”.",
        "‘{track}’ FX 리턴이 필요한 센드가 있습니다."
    )
}

pub(super) fn whole_inserts(locale: Locale, track: &str) -> String {
    sentence!(
        locale,
        "The inserts on “{track}” change together.",
        "‘{track}’의 인서트는 함께 바뀌어야 합니다."
    )
}

pub(super) fn whole_send(locale: Locale, source: &str, target: &str) -> String {
    sentence!(
        locale,
        "The send “{source}” → “{target}” changes with its level, pan and mode.",
        "센드 ‘{source}’ → ‘{target}’의 레벨, 팬, 모드는 함께 바뀌어야 합니다."
    )
}

pub(super) fn needs_clip(locale: Locale, clip: &str) -> String {
    sentence!(
        locale,
        "Notes or controllers need the clip “{clip}”.",
        "‘{clip}’ 클립이 필요한 음표나 컨트롤러가 있습니다."
    )
}

pub(super) fn needs_contents(locale: Locale, clip: &str) -> String {
    sentence!(
        locale,
        "“{clip}” would return without all of its notes and controllers.",
        "‘{clip}’ 클립의 음표나 컨트롤러 일부가 빠집니다."
    )
}

pub(super) fn whole_placement(locale: Locale, clip: &str) -> String {
    sentence!(
        locale,
        "The position and source of “{clip}” change together.",
        "‘{clip}’의 위치와 소스는 함께 바뀌어야 합니다."
    )
}

pub(super) fn overlap(locale: Locale, first: &str, second: &str) -> String {
    sentence!(
        locale,
        "“{first}” and “{second}” would overlap.",
        "‘{first}’ 클립과 ‘{second}’ 클립이 겹칩니다."
    )
}

pub(super) fn outside_source(locale: Locale, clip: &str) -> String {
    sentence!(
        locale,
        "“{clip}” would extend beyond its audio file.",
        "‘{clip}’ 클립이 오디오 파일 범위를 벗어납니다."
    )
}

pub(super) fn outside_clip(locale: Locale, clip: &str) -> String {
    sentence!(
        locale,
        "Notes or controllers in “{clip}” would collide or fall outside it.",
        "‘{clip}’의 음표나 컨트롤러가 서로 충돌하거나 클립을 벗어납니다."
    )
}

pub(super) fn clip_fades(locale: Locale, clip: &str) -> String {
    sentence!(
        locale,
        "The fades on “{clip}” would no longer fit.",
        "‘{clip}’의 페이드가 클립 길이에 맞지 않습니다."
    )
}

pub(super) fn crossfade(locale: Locale, left: &str, right: &str) -> String {
    sentence!(
        locale,
        "The crossfade between “{left}” and “{right}” would no longer fit.",
        "‘{left}’ 클립과 ‘{right}’ 클립의 크로스페이드가 맞지 않습니다."
    )
}
pub(super) const SELECT_SOLO: Message = Message::new(
    "Select a track to listen to it alone.",
    "따로 들을 트랙을 선택하세요.",
);
pub(super) const ABSENT: Message = Message::new("Track not present · silent", "트랙 없음 · 무음");
pub(super) const SILENT: Message = Message::new("Silent in this range", "이 구간은 무음");
pub(super) const EMPTY_CHANGES: Message = Message::new("No music changes", "음악 변경 없음");
pub(super) const LOADING_ROWS: Message = Message::new("Comparing versions…", "버전 비교 중…");
pub(super) const ORIGINAL: Message = Message::new("Original", "원래 측정값");
pub(super) const ADJUSTED: Message = Message::new("Listening", "청취 보정값");
pub(super) const MATCHED: Message = Message::new("Loudness matched", "라우드니스 매칭됨");
pub(super) const UNMATCHED: Message = Message::new("Loudness not matched", "라우드니스 매칭 안 됨");
pub(super) const CANCELLED: Message =
    Message::new("Comparison render canceled", "비교 렌더링 취소됨");
pub(super) const PLAY_FAILED: Message = Message::new(
    "Couldn’t play the comparison. Check the output and try Listen again.",
    "비교를 재생할 수 없습니다. 출력을 확인하고 다시 듣기를 누르세요.",
);
pub(super) const RENDER_FAILED: Message = Message::new(
    "Couldn’t render the comparison. Check its sources and retry.",
    "비교를 렌더링할 수 없습니다. 소스를 확인하고 다시 시도하세요.",
);
pub(super) const EMPTY: Message = Message::new(
    "Neither version contains playable material in this range.",
    "두 버전 모두 이 구간에 재생할 자료가 없습니다.",
);
pub(super) const EMPTY_RANGE: Message = Message::new(
    "This range is too short to compare. Select a longer range.",
    "비교하기에 구간이 너무 짧습니다. 더 긴 구간을 선택하세요.",
);
pub(super) const RECORDING: Message = Message::new(
    "Finish recording before listening.",
    "녹음이 끝난 뒤 들을 수 있습니다.",
);
pub(super) const LOCATE_RECORDING: Message = Message::new(
    "Finish recording before locating a change.",
    "녹음이 끝난 뒤 변경 위치를 볼 수 있습니다.",
);
pub(super) const MONITORING: Message = Message::new(
    "Turn off input monitoring before listening.",
    "입력 모니터링을 끈 뒤 들을 수 있습니다.",
);
pub(super) const MIDI: Message = Message::new(
    "Turn off live MIDI input before listening.",
    "실시간 MIDI 입력을 끈 뒤 들을 수 있습니다.",
);
pub(super) const OUTPUT: Message = Message::new(
    "Finish changing the output before listening.",
    "출력 설정을 마친 뒤 들을 수 있습니다.",
);
pub(super) const PANIC: Message = Message::new(
    "Resume output before listening.",
    "출력을 재개한 뒤 들을 수 있습니다.",
);
pub(super) const ANALYSIS_ONLY: Message = Message::new(
    "48 kHz analysis only. Select an available output to listen.",
    "48 kHz 분석 전용입니다. 청취하려면 사용 가능한 출력을 선택하세요.",
);
pub(super) const BUFFERING: Message = Message::new("Preparing output…", "출력 준비 중…");
pub(super) const ENDED: Message = Message::new("Listening complete", "청취 완료");
pub(super) const HEARD_B: Message = Message::new("B played", "B 재생됨");

pub(super) fn render_error(error: AuditionError) -> Notice {
    match error {
        AuditionError::Empty => EMPTY.into(),
        AuditionError::EmptyRange => EMPTY_RANGE.into(),
        AuditionError::Cancelled => CANCELLED.into(),
        _ => Notice::detail(RENDER_FAILED, error.to_string()),
    }
}

pub(super) fn progress(locale: Locale, percent: u8) -> String {
    sentence!(
        locale,
        "Rendering comparison · {percent}%",
        "비교 렌더링 중 · {percent}%"
    )
}

pub(super) fn position(time: Time, tempo: &TempoMap) -> String {
    let steps = (tempo.beat_at(time) * 4.).round() as usize;
    messages::transport::bar_position(steps / 16 + 1, steps / 4 % 4 + 1, steps % 4 + 1)
}

pub(super) fn range(locale: Locale, range: &Range<Time>, tempo: &TempoMap) -> String {
    let start = position(range.start, tempo);
    let end = position(range.end, tempo);
    let [from, to] = [range.start.seconds(), range.end.seconds()];
    sentence!(
        locale,
        "{start}–{end}\n{from:.3}–{to:.3} s",
        "{start}–{end}\n{from:.3}–{to:.3}초"
    )
}

pub(super) fn listening(locale: Locale, offset_frames: u64, rate_hz: u32) -> String {
    let seconds = offset_frames as f64 / f64::from(rate_hz);
    sentence!(
        locale,
        "Listening · +{seconds:.2} s",
        "청취 중 · +{seconds:.2}초"
    )
}

pub(super) const fn sign(kind: MusicChangeKind) -> &'static str {
    match kind {
        MusicChangeKind::Added => "+",
        MusicChangeKind::Removed => "−",
        MusicChangeKind::Changed => "Δ",
    }
}

fn param(param: Param) -> Message {
    use messages::adjustment as a;
    match param {
        Param::Gain(_) => a::GAIN,
        Param::Send(..) => Message::new("Send level", "센드 레벨"),
        Param::SendPan(..) => Message::new("Send pan", "센드 팬"),
        Param::Pan(_) => a::PAN,
        Param::ClipGain(_) => a::CLIP_GAIN,
        Param::Velocity(_) => a::VELOCITY,
    }
}

pub(super) fn property(key: MusicChangeKey) -> Message {
    let name = Message::new("Name", "이름");
    let instrument = Message::new("Instrument", "악기");
    let position = Message::new("Position", "위치");
    let length = Message::new("Duration", "길이");
    let source = Message::new("Source", "소스");
    let channel = Message::new("MIDI channel", "MIDI 채널");
    match key {
        MusicChangeKey::Tempo => Message::new("Tempo", "템포"),
        MusicChangeKey::Channel(_, property) => match property {
            ChannelProperty::Presence => TRACK,
            ChannelProperty::Name => name,
            ChannelProperty::Instrument => instrument,
            ChannelProperty::Order => Message::new("Track order", "트랙 순서"),
            ChannelProperty::Inserts => messages::mixer::INSERTS,
            ChannelProperty::InsertOrder(_) => Message::new("Insert position", "인서트 위치"),
            ChannelProperty::InsertBypass(_) => messages::mixer::BYPASS,
            ChannelProperty::InsertState(_) => Message::new("Insert settings", "인서트 설정"),
            ChannelProperty::SendMode(_) => Message::new("Send mode", "센드 모드"),
            ChannelProperty::Value(value) => param(value),
            ChannelProperty::Automation(Param::Gain(_)) => {
                Message::new("Volume automation", "볼륨 자동화")
            }
            ChannelProperty::Automation(Param::Pan(_)) => {
                Message::new("Pan automation", "팬 자동화")
            }
            ChannelProperty::Automation(_) => Message::new("Automation", "자동화"),
            ChannelProperty::Mute => messages::timeline::MUTE,
            ChannelProperty::Solo => messages::timeline::SOLO,
        },
        MusicChangeKey::Clip(_, property) => match property {
            ClipProperty::Presence => Message::new("Clip", "클립"),
            ClipProperty::Name => name,
            ClipProperty::Position => position,
            ClipProperty::Source => source,
            ClipProperty::Value(value) => param(value),
            ClipProperty::FadeIn => messages::adjustment::FADE_IN,
            ClipProperty::FadeOut => messages::adjustment::FADE_OUT,
        },
        MusicChangeKey::Crossfade(..) => messages::adjustment::CROSSFADE,
        MusicChangeKey::Take(_, property) => match property {
            TakeProperty::Presence | TakeProperty::Kind => Message::new("Take", "테이크"),
            TakeProperty::Position => position,
            TakeProperty::Source => source,
            TakeProperty::Gain => messages::adjustment::GAIN,
        },
        MusicChangeKey::Note(_, property) => match property {
            NoteProperty::Presence => Message::new("Note", "음표"),
            NoteProperty::Position => position,
            NoteProperty::Duration => length,
            NoteProperty::Channel => channel,
            NoteProperty::Pitch => Message::new("Pitch", "음높이"),
            NoteProperty::Velocity => messages::editor::VELOCITY,
        },
        MusicChangeKey::Cc(_, property) => match property {
            CcProperty::Presence => Message::new("MIDI CC", "MIDI CC"),
            CcProperty::Position => position,
            CcProperty::Channel => channel,
            CcProperty::Controller => Message::new("CC number", "CC 번호"),
            CcProperty::Value => Message::new("CC value", "CC 값"),
        },
    }
}

fn source_label(source: ClipSource) -> String {
    match source {
        ClipSource::Midi => "MIDI".into(),
        ClipSource::Wav { source, .. } => {
            format!(
                "WAV · {:.3}s · {} Hz",
                source.start.seconds(),
                source.fingerprint.rate_hz
            )
        }
    }
}

fn take_label(locale: Locale, kind: TakeKind) -> &'static str {
    match kind {
        TakeKind::Original => Message::new("Original", "원본"),
        _ => Message::new("Recorded", "녹음"),
    }
    .in_locale(locale)
}

pub(super) fn value(
    key: MusicChangeKey,
    side: &ChangeSide,
    tempo: &TempoMap,
    locale: Locale,
) -> String {
    match &side.value {
        MusicValue::Tempo(tempo) => format!("{} BPM", tempo.bpm()),
        MusicValue::Channel { name, .. }
        | MusicValue::Clip { name, .. }
        | MusicValue::Name(name) => name.to_string(),
        MusicValue::Instrument {
            name,
            state_changed,
        } => {
            let change = if *state_changed {
                Message::new("Settings changed", "음색 변경")
            } else {
                Message::new("Instrument changed", "악기 교체")
            };
            format!(
                "{} · {}",
                name.as_deref().unwrap_or("—"),
                change.in_locale(locale)
            )
        }
        MusicValue::Order(order) => (order + 1).to_string(),
        MusicValue::Inserts(inserts) => inserts.join(", "),
        MusicValue::InsertOrder { name, index } => format!("{name} · {}", index + 1),
        MusicValue::InsertBypass { name, bypassed } => {
            format!(
                "{name} · {}",
                messages::mixer::device_status(locale, *bypassed)
            )
        }
        MusicValue::InsertState { name, updated } => {
            let state = if *updated {
                Message::new("Updated settings", "변경된 설정")
            } else {
                Message::new("Previous settings", "이전 설정")
            }
            .in_locale(locale);
            format!("{name} · {state}")
        }
        MusicValue::SendMode { target, mode } => {
            let enabled = if mode.enabled {
                messages::mixer::ON
            } else {
                messages::mixer::OFF
            }
            .in_locale(locale);
            let tap = if mode.pre_fader {
                Message::new("Pre-fader", "페이더 전")
            } else {
                Message::new("Post-fader", "페이더 후")
            }
            .in_locale(locale);
            let pan = if mode.pan_locked {
                Message::new("Pan locked", "팬 연동")
            } else {
                Message::new("Independent pan", "팬 개별 조정")
            }
            .in_locale(locale);
            format!("{target} · {enabled} · {tap} · {pan}")
        }
        MusicValue::Level(value) => match key {
            MusicChangeKey::Channel(
                _,
                ChannelProperty::Value(Param::Pan(_) | Param::SendPan(..)),
            ) => {
                format!("{value:+.0}")
            }
            MusicChangeKey::Channel(_, ChannelProperty::Value(param))
                if param.is_silent_send(*value) =>
            {
                "−∞ dB".into()
            }
            MusicChangeKey::Clip(_, ClipProperty::Value(Param::Velocity(_))) => {
                format!("{value:.0}%")
            }
            _ => messages::comparison::db(*value),
        },
        MusicValue::Automation {
            enabled,
            points,
            changed,
        } => {
            let read = if *enabled {
                Message::new("Read on", "읽기 켜짐")
            } else {
                Message::new("Read off", "읽기 꺼짐")
            }
            .in_locale(locale);
            let point_unit = if *points == 1 { "point" } else { "points" };
            if let Some(point) = changed {
                let pulse = point.pulse();
                let value = if matches!(
                    key,
                    MusicChangeKey::Channel(_, ChannelProperty::Automation(Param::Pan(_)))
                ) {
                    format!("{:+.0}", point.value())
                } else {
                    messages::comparison::db(point.value())
                };
                let shape = match point.interpolation() {
                    Interpolation::Linear => Message::new("Linear", "직선"),
                    Interpolation::Smooth => Message::new("Smooth", "부드럽게"),
                }
                .in_locale(locale);
                sentence!(
                    locale,
                    "{read} · {points} {point_unit} · Pulse {pulse}: {value} · {shape}",
                    "{read} · 점 {points}개 · {pulse}펄스: {value} · {shape}"
                )
            } else {
                sentence!(
                    locale,
                    "{read} · {points} {point_unit}",
                    "{read} · 점 {points}개"
                )
            }
        }
        MusicValue::Toggle(on) => if *on {
            Message::new("On", "켜짐")
        } else {
            Message::new("Off", "꺼짐")
        }
        .in_locale(locale)
        .into(),
        MusicValue::Position => side.range.as_ref().map_or_else(
            || "—".into(),
            |span| {
                format!(
                    "{}–{}",
                    position(span.time.start, tempo),
                    position(span.time.end, tempo)
                )
            },
        ),
        MusicValue::ClipSource(source) => source_label(*source),
        MusicValue::Fade(time) => format!("{:.2} ms", time.seconds() * 1000.),
        MusicValue::Crossfade(fade) => format!(
            "{:.2} ms",
            Time::from_ticks(fade.before_ticks + fade.after_ticks).seconds() * 1000.
        ),
        MusicValue::TakeKind(kind) => take_label(locale, *kind).into(),
        MusicValue::WavTake { kind, gain_db, .. } => format!(
            "{} · {}",
            take_label(locale, *kind),
            messages::comparison::db(*gain_db)
        ),
        MusicValue::WavSource(source) => source_label(ClipSource::Wav {
            source: *source,
            take: None,
        }),
        MusicValue::MidiTake(take) => take_label(locale, take.kind()).into(),
        MusicValue::Note { note, .. } => match key {
            MusicChangeKey::Note(_, NoteProperty::Duration) => format!(
                "{:.3} ♩",
                note.duration_pulses as f64 / foil_project::time::MIDI_PPQ as f64
            ),
            MusicChangeKey::Note(_, NoteProperty::Channel) => (note.channel + 1).to_string(),
            MusicChangeKey::Note(_, NoteProperty::Pitch) => {
                crate::editor::piano::pitch_name(note.pitch)
            }
            MusicChangeKey::Note(_, NoteProperty::Velocity) => note.velocity.to_string(),
            MusicChangeKey::Note(_, NoteProperty::Position) => side
                .range
                .as_ref()
                .map_or_else(|| "—".into(), |span| position(span.time.start, tempo)),
            _ => format!(
                "{} · v{}",
                crate::editor::piano::pitch_name(note.pitch),
                note.velocity
            ),
        },
        MusicValue::Cc { point, .. } => match key {
            MusicChangeKey::Cc(_, CcProperty::Position) => side
                .range
                .as_ref()
                .map_or_else(|| "—".into(), |span| position(span.time.start, tempo)),
            MusicChangeKey::Cc(_, CcProperty::Channel) => (point.channel + 1).to_string(),
            MusicChangeKey::Cc(_, CcProperty::Controller) => point.controller.to_string(),
            MusicChangeKey::Cc(_, CcProperty::Value) => point.value.to_string(),
            _ => format!("CC{} · {}", point.controller, point.value),
        },
    }
}
