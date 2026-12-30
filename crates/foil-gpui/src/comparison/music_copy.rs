use foil_audio::AuditionError;
use foil_project::{
    review::music::{
        CcProperty, ChangeSide, ChannelProperty, ClipProperty, ClipSource, MusicChange,
        MusicChangeKey, MusicChangeKind, MusicRange, MusicValue, NoteProperty, TakeProperty,
    },
    session::{
        ChannelId, Param, Session, TakeKind,
        automation::Interpolation,
        timing::{AudioPlacement, AudioTempo, FileTiming, Marker, MarkerBase},
        versions::{PassagePlacement, SongSnapshot},
    },
    time::{MIDI_PPQ, MeterChange, TempoMap, TempoPoint, TempoRate, Time, Transition},
};
use std::ops::Range;

use crate::messages::{self, Locale, Message, Notice, catalog, sentence};

catalog! { "changes":
    pub(super) const COMPARE = "Compare", "비교";
    pub(super) const CHECKPOINT = "Compare checkpoint", "체크포인트 비교";
    pub(super) const TRACK = "Track", "트랙";
    pub(crate) const LISTEN = "Listen", "듣기";
    pub(super) const CONTEXT = "Context", "전체 믹스";
    pub(crate) const LOOP_HINT =
        "Stop listening to change the audition loop.",
        "청취를 멈춘 뒤 반복 여부를 바꿀 수 있습니다.";
    pub(super) const SOLO = "Solo track", "트랙만 듣기";
    pub(super) const HISTORY_CHECKS =
        "Check the changes to restore from A. B plays the current working mix.",
        "A에서 복원할 변경을 선택하세요. B는 현재 작업본 믹스를 재생합니다.";
    pub(super) const PREVIEW_CHECKS =
        "A plays the current working mix. B adds the checked changes.",
        "A는 현재 작업본, B는 선택한 변경을 복원한 결과입니다.";
    pub(super) const PREVIEW_RESTORE = "Hear result", "복원 결과 듣기";
    pub(super) const PREVIEW_BLOCKED =
        "These changes can’t be restored alone. Choose Restore selected… to see what they need.",
        "이 변경만 복원할 수 없습니다. ‘선택한 변경 복원…’에서 함께 필요한 변경을 확인하세요.";
    pub(super) const RESTORE_CHANGES = "Restore selected…", "선택한 변경 복원…";
    pub(super) const RESTORE_CHANGES_TITLE = "Restore the selected changes?", "선택한 변경을 복원할까요?";
    pub(super) const FILTER_CHANGES = "Filter changes", "변경 필터";
    pub(super) const NO_MATCHES = "No matching changes.", "일치하는 변경이 없습니다.";
    pub(super) const MERGE = "Merge", "병합";
    pub(super) const MERGE_MENU = "Merge…", "병합…";
    pub(super) const NO_CONFLICTS = "No conflicts.", "충돌이 없습니다.";
    pub(super) const NO_INCOMING = "No changes come in without a conflict.", "충돌 없이 들어올 변경이 없습니다.";
    pub(super) const KEEP_CURRENT = "Keep current", "현재 것 유지";
    pub(super) const USE_INCOMING = "Use incoming", "가져올 것 사용";
    pub(super) const KEEP_BOTH = "Keep both", "둘 다 유지";
    pub(super) const KEEP_BOTH_HINT =
        "Adds the incoming clips on a new track.",
        "가져올 클립을 새 트랙에 추가합니다.";
    pub(super) const NOTHING_TO_MERGE = "Nothing to merge.", "병합할 변경이 없습니다.";
    pub(super) const ONE_UNDO = "One Undo reverses the merge.", "실행 취소 한 번으로 되돌릴 수 있습니다.";
    pub(super) const PICK_ALL = "Select all", "모두 선택";
    pub(super) const CLEAR_PICKS = "Clear selection", "선택 해제";
    pub(super) const PICK_SHOWN = "Select shown", "표시된 항목 선택";
    pub(super) const CLEAR_SHOWN = "Clear shown", "표시된 항목 해제";
    pub(super) const BLOCKED = "Can’t restore these alone", "이 변경만 복원할 수 없음";
    pub(super) const NEEDED = "Also needed", "함께 필요한 변경";
    pub(super) const UNCHECK =
        "Cancel and uncheck the affected changes to continue.",
        "계속하려면 취소한 뒤 해당 변경을 선택 해제하세요.";
    pub(super) const NO_EFFECT =
        "The song already matches. Nothing was changed.",
        "곡이 이미 일치합니다. 바뀐 내용이 없습니다.";
    pub(super) const BRING_BARS = "Bring bars…", "마디 가져오기…";
    pub(super) const PASSAGE_TITLE = "Bring bars from this version", "이 버전에서 마디 가져오기";
    pub(super) const BRING = "Replace bars", "마디 바꾸기";
    pub(super) const FROM_BAR = "From bar", "시작 마디";
    pub(super) const THROUGH_BAR = "Through bar", "끝 마디";
    pub(super) const PLACE_AT_BAR = "Place at bar", "놓을 마디";
    pub(super) const SAME_BAR = "Same", "같은 위치";
    pub(super) const PASSAGE_TRACKS = "Tracks", "트랙";
    pub(super) const PASSAGE_AUTOMATION =
        "Volume, pan and plug-in automation",
        "볼륨·팬·플러그인 자동화 포함";
    pub(super) const PASSAGE_LEFT_OUT =
        "“{track}” · {device}: {parameter} automation doesn’t come along. The plug-in or its curve is missing in one version.",
        "‘{track}’ · {device}: {parameter} 자동화는 가져오지 않습니다. 한쪽 버전에 플러그인이나 곡선이 없습니다.";
    pub(super) const NO_TRACKS = "Choose at least one track.", "트랙을 하나 이상 선택하세요.";
    pub(super) const NO_SHARED_TRACKS =
        "The two versions share no tracks.",
        "두 버전에 공통으로 있는 트랙이 없습니다.";
    pub(super) const INVALID_BAR = "Enter bar numbers from 1.", "1 이상의 마디 번호를 입력하세요.";
    pub(super) const REVERSED_BARS =
        "The last bar comes before the first.",
        "끝 마디가 시작 마디보다 앞에 있습니다.";
    pub(super) const TAKE_ALIGNMENT =
        "A take’s position and source change together.",
        "테이크의 위치와 소스는 함께 바뀌어야 합니다.";
    pub(super) const NEEDS_TAKE =
        "A clip needs a take that isn’t selected.",
        "선택하지 않은 테이크를 사용하는 클립이 있습니다.";
    pub(super) const RELINKED =
        "The audio file was relinked, so its earlier link can’t be restored.",
        "오디오 파일이 다시 연결되어 이전 연결을 복원할 수 없습니다.";
    pub(super) const TRACK_LIMIT = "The song would have too many tracks.", "트랙 수가 한도를 넘습니다.";
    pub(super) const GROUP_LIMIT = "The song would have too many groups.", "그룹 수가 한도를 넘습니다.";
    pub(super) const ROUTING_CYCLE =
        "Restoring this would create a routing loop.",
        "복원하면 라우팅이 순환됩니다.";
    pub(super) const RETURN_LIMIT =
        "The song would have too many FX returns.",
        "FX 리턴 수가 한도를 넘습니다.";
    pub(super) const TIME_LIMIT =
        "Some music would move past the longest supported song.",
        "일부 음악이 지원하는 곡 길이를 벗어납니다.";
    pub(super) const SELECT_SOLO = "Select a track to listen to it alone.", "따로 들을 트랙을 선택하세요.";
    pub(super) const ABSENT = "Track not present · silent", "트랙 없음 · 무음";
    pub(super) const SILENT = "Silent in this range", "이 구간은 무음";
    pub(super) const EMPTY_CHANGES = "No music changes", "음악 변경 없음";
    pub(super) const LOADING_ROWS = "Comparing versions…", "버전 비교 중…";
    pub(super) const ORIGINAL_MEASUREMENT = "Original", "원래 측정값";
    pub(super) const ADJUSTED_MEASUREMENT = "Listening", "청취 보정값";
    pub(crate) const MATCHED = "Loudness matched", "라우드니스 매칭됨";
    pub(super) const UNMATCHED = "Loudness not matched", "라우드니스 매칭 안 됨";
    pub(super) const CANCELLED = "Comparison render canceled", "비교 렌더링 취소됨";
    pub(crate) const PLAY_FAILED =
        "Couldn’t play the comparison. Check the output and try Listen again.",
        "비교를 재생할 수 없습니다. 출력을 확인하고 다시 듣기를 누르세요.";
    pub(crate) const RENDER_FAILED =
        "Couldn’t render the comparison. Check its sources and retry.",
        "비교를 렌더링할 수 없습니다. 소스를 확인하고 다시 시도하세요.";
    pub(super) const EMPTY =
        "Neither version contains playable material in this range.",
        "두 버전 모두 이 구간에 재생할 자료가 없습니다.";
    pub(crate) const EMPTY_RANGE =
        "This range is too short to compare. Select a longer range.",
        "비교하기에 구간이 너무 짧습니다. 더 긴 구간을 선택하세요.";
    pub(super) const LISTEN_WHILE_RECORDING =
        "Finish recording before listening.",
        "녹음이 끝난 뒤 들을 수 있습니다.";
    pub(super) const LOCATE_RECORDING =
        "Finish recording before locating a change.",
        "녹음이 끝난 뒤 변경 위치를 볼 수 있습니다.";
    pub(super) const LISTEN_WHILE_MONITORING =
        "Turn off input monitoring before listening.",
        "입력 모니터링을 끈 뒤 들을 수 있습니다.";
    pub(super) const LISTEN_WHILE_MIDI_INPUT =
        "Turn off live MIDI input before listening.",
        "실시간 MIDI 입력을 끈 뒤 들을 수 있습니다.";
    pub(super) const LISTEN_WHILE_OUTPUT_CHANGES =
        "Finish changing the output before listening.",
        "출력 설정을 마친 뒤 들을 수 있습니다.";
    pub(crate) const ANALYSIS_ONLY =
        "48 kHz analysis only. Select an available output to listen.",
        "48 kHz 분석 전용입니다. 청취하려면 사용 가능한 출력을 선택하세요.";
    pub(super) const BUFFERING = "Preparing output…", "출력 준비 중…";
    pub(super) const ENDED = "Listening complete", "청취 완료";
    pub(super) const HEARD_B = "B played", "B 재생됨";
    pub(super) const SHOWN_SELECTION =
        "{selection} · {count} shown",
        "{selection} · {count}개 표시";
    pub(super) const SHOWN_COUNT = "{count} shown", "{count}개 표시";
    pub(super) const CONFLICTS = "Conflicts · {count}", "충돌 · {count}";
    pub(super) const INCOMING = "Incoming · {count}", "들어올 변경 · {count}";
    pub(super) const UNDECIDED_ONE =
        "Decide {count} conflict to merge.",
        "충돌 {count}개를 결정하면 병합할 수 있습니다.";
    pub(super) const UNDECIDED_MANY =
        "Decide {count} conflicts to merge.",
        "충돌 {count}개를 결정하면 병합할 수 있습니다.";
    pub(super) const MERGE_INTO = "Merge into {branch}", "{branch}에 병합";
    pub(super) const MERGE_HINT =
        "A plays {current}. B adds “{other}”; undecided conflicts keep the current version.",
        "A는 {current}, B는 ‘{other}’를 병합한 결과입니다. 정하지 않은 충돌은 현재 것을 유지합니다.";
    pub(super) const GROUP_CHANGES = "{title} · {count} changes", "{title} · 변경 {count}개";
    pub(super) const RESTORED_ONE = "{branch} + {count} change", "{branch} + 변경 {count}개";
    pub(super) const RESTORED_MANY = "{branch} + {count} changes", "{branch} + 변경 {count}개";
    pub(super) const PASSAGE_SCOPE =
        "Replace bars in “{branch}” with bars from “{source}”. Other tracks stay, and one Undo reverses it.",
        "‘{branch}’의 마디를 ‘{source}’의 마디로 바꿉니다. 다른 트랙은 그대로 두며, 실행 취소 한 번으로 되돌립니다.";
    pub(super) const PLACEMENT_FROM = "From", "원본";
    pub(super) const PLACEMENT_TO = "To", "대상";
    pub(super) const PLACEMENT_BARS_ONE = "bar {first}", "{first}마디";
    pub(super) const PLACEMENT_BARS_MANY = "bars {first}–{last}", "{first}–{last}마디";
    pub(super) const PLACEMENT_METERS =
        "Time signatures differ: {source} from the source, {target} here. Beats are kept, so bar lines fall elsewhere.",
        "박자가 다릅니다: 원본 {source}, 대상 {target}. 박은 그대로 유지해 마디선 위치가 달라집니다.";
    pub(super) const PLACEMENT_ENDS_INSIDE =
        "The result ends at {position}, between bar lines.",
        "결과는 마디선 사이인 {position}에서 끝납니다.";
    pub(super) const ALIGNED_BY_TIME = "Aligned by time", "경과 시간 기준";
    pub(super) const AUDIO_ENDS_EARLY =
        "Audio keeps its length: it ends at {position}, {seconds} s before the bars do.",
        "오디오는 원래 길이를 유지해 마디 끝보다 {seconds}초 이른 {position}에서 끝납니다.";
    pub(super) const AUDIO_ENDS_LATE =
        "Audio keeps its length: it ends at {position}, {seconds} s after the bars, and replaces audio there.",
        "오디오는 원래 길이를 유지해 마디 끝보다 {seconds}초 늦은 {position}에서 끝나며, 그 구간의 오디오도 바꿉니다.";
    pub(super) const RESTORE_SCOPE =
        "Bring these changes from “{source}” into “{branch}”. Everything else stays, and one Undo reverses them all.",
        "‘{source}’의 아래 변경을 ‘{branch}’로 가져옵니다. 나머지는 그대로 두며, 실행 취소 한 번으로 모두 되돌립니다.";
    pub(super) const UNDO_ADDITION = "Remove", "제거";
    pub(super) const UNDO_REMOVAL = "Bring back", "되살리기";
    pub(super) const UNDO_CHANGE = "Change back", "되돌리기";
    pub(super) const INCLUDE_ONE = "Include 1 more change", "변경 1개 더 포함";
    pub(super) const INCLUDE_MANY = "Include {count} more changes", "변경 {count}개 더 포함";
    pub(super) const WITHOUT_CLIPS_ONE =
        "“{track}” returns without {count} clip you didn’t select.",
        "‘{track}’ 트랙은 선택하지 않은 클립 {count}개 없이 복원됩니다.";
    pub(super) const WITHOUT_CLIPS_MANY =
        "“{track}” returns without {count} clips you didn’t select.",
        "‘{track}’ 트랙은 선택하지 않은 클립 {count}개 없이 복원됩니다.";
    pub(super) const NEEDS_TRACK =
        "Clips or takes need the track “{track}”.",
        "‘{track}’ 트랙이 필요한 클립이나 테이크가 있습니다.";
    pub(super) const NEEDS_RETURN =
        "Sends need the FX return “{track}”.",
        "‘{track}’ FX 리턴이 필요한 센드가 있습니다.";
    pub(super) const NEEDS_GROUP =
        "Routing needs the group “{track}”.",
        "‘{track}’ 그룹이 필요한 라우팅이 있습니다.";
    pub(super) const NEEDS_SIDECHAIN =
        "A sidechain needs the channel “{track}”.",
        "사이드체인 소스인 ‘{track}’ 채널이 필요합니다.";
    pub(super) const WHOLE_INSERTS =
        "The inserts on “{track}” change together.",
        "‘{track}’의 인서트는 함께 바뀌어야 합니다.";
    pub(super) const WHOLE_INSTRUMENT =
        "The instrument on “{track}” changes with its automation.",
        "‘{track}’의 악기는 자동화와 함께 바뀌어야 합니다.";
    pub(super) const WHOLE_FREEZE =
        "Everything on “{track}” changes together, because it is frozen in one version.",
        "‘{track}’은(는) 한 버전에서 프리즈되어 있어 트랙의 내용 전체가 함께 바뀌어야 합니다.";
    pub(super) const FREEZE = "Freeze", "프리즈";
    pub(super) const FROZEN_AUDIO = "Frozen audio track", "프리즈된 오디오 트랙";
    pub(super) const FROZEN_INSTRUMENT = "Frozen instrument track", "프리즈된 악기 트랙";
    pub(super) const WHOLE_SEND =
        "The send “{source}” → “{target}” changes with its level, pan and mode.",
        "센드 ‘{source}’ → ‘{target}’의 레벨, 팬, 모드는 함께 바뀌어야 합니다.";
    pub(super) const NEEDS_CLIP =
        "Notes or controllers need the clip “{clip}”.",
        "‘{clip}’ 클립이 필요한 음표나 컨트롤러가 있습니다.";
    pub(super) const NEEDS_CONTENTS =
        "“{clip}” would return without all of its notes and controllers.",
        "‘{clip}’ 클립의 음표나 컨트롤러 일부가 빠집니다.";
    pub(super) const WHOLE_PLACEMENT =
        "The position and source of “{clip}” change together.",
        "‘{clip}’의 위치와 소스는 함께 바뀌어야 합니다.";
    pub(super) const CLIPS_OVERLAP =
        "“{first}” and “{second}” would overlap.",
        "‘{first}’ 클립과 ‘{second}’ 클립이 겹칩니다.";
    pub(super) const TOO_MANY_LAYERS =
        "Too much overlapping audio would play at once on “{track}”. Turn off Play overlaps.",
        "‘{track}’에서 동시에 재생할 겹친 오디오가 너무 많습니다. 겹친 오디오 함께 재생을 끄세요.";
    pub(super) const OUTSIDE_SOURCE =
        "“{clip}” would extend beyond its audio file.",
        "‘{clip}’ 클립이 오디오 파일 범위를 벗어납니다.";
    pub(super) const OUTSIDE_CLIP =
        "Notes or controllers in “{clip}” would collide or fall outside it.",
        "‘{clip}’의 음표나 컨트롤러가 서로 충돌하거나 클립을 벗어납니다.";
    pub(super) const CLIP_FADES_MISFIT =
        "The fades on “{clip}” would no longer fit.",
        "‘{clip}’의 페이드가 클립 길이에 맞지 않습니다.";
    pub(super) const CROSSFADE_MISFIT =
        "The crossfade between “{left}” and “{right}” would no longer fit.",
        "‘{left}’ 클립과 ‘{right}’ 클립의 크로스페이드가 맞지 않습니다.";
    pub(super) const PROGRESS =
        "Rendering comparison · {percent}%",
        "비교 렌더링 중 · {percent}%";
    pub(super) const RANGE_TIMES =
        "{start}–{end}\n{from}–{to} s",
        "{start}–{end}\n{from}–{to}초";
    pub(super) const LISTENING_AT = "Listening · +{seconds} s", "청취 중 · +{seconds}초";
    pub(super) const SEND_LEVEL = "Send level", "센드 레벨";
    pub(super) const SEND_PAN = "Send pan", "센드 팬";
    pub(super) const NAME = "Name", "이름";
    pub(super) const INSTRUMENT = "Instrument", "악기";
    pub(super) const POSITION = "Position", "위치";
    pub(super) const DURATION = "Duration", "길이";
    pub(super) const SOURCE = "Source", "소스";
    pub(super) const MIDI_CHANNEL = "MIDI channel", "MIDI 채널";
    pub(super) const TEMPO = "Tempo", "템포";
    pub(super) const TIME_SIGNATURE = "Time signature", "박자";
    pub(super) const MARKERS = "Markers", "마커";
    pub(super) const NO_TEMPO_POINT = "No point", "점 없음";
    pub(super) const NO_METER_CHANGE = "No change", "박자 변경 없음";
    pub(super) const NO_MARKER = "No marker", "마커 없음";
    pub(super) const MARKERS_AT_BARS = "Musical positions", "음악 위치 기준";
    pub(super) const MARKERS_AT_TIMES = "Time positions", "절대 시간 기준";
    pub(super) const CURVE = "Curve", "곡선";
    pub(super) const MORE_DIFFERENCES = "{value} · {count} more", "{value} · 외 {count}건";
    pub(super) const TRACK_ORDER = "Track order", "트랙 순서";
    pub(super) const INSERT_POSITION = "Insert position", "인서트 위치";
    pub(super) const INSERT_SETTINGS = "Insert settings", "인서트 설정";
    pub(super) const SEND_MODE = "Send mode", "센드 모드";
    pub(super) const VOLUME_AUTOMATION = "Volume automation", "볼륨 자동화";
    pub(super) const PAN_AUTOMATION = "Pan automation", "팬 자동화";
    pub(super) const AUTOMATION = "Automation", "자동화";
    pub(super) const CLIP = "Clip", "클립";
    pub(super) const TAKE = "Take", "테이크";
    pub(super) const NOTE = "Note", "음표";
    pub(super) const PITCH = "Pitch", "음높이";
    pub(super) const MIDI_CC = "MIDI CC", "MIDI CC";
    pub(super) const CC_NUMBER = "CC number", "CC 번호";
    pub(super) const CC_VALUE = "CC value", "CC 값";
    pub(super) const ORIGINAL_TAKE = "Original", "원본";
    pub(super) const RECORDED_TAKE = "Recorded", "녹음";
    pub(super) const INSTRUMENT_SETTINGS_CHANGED = "Settings changed", "음색 변경";
    pub(super) const INSTRUMENT_CHANGED = "Instrument changed", "악기 교체";
    pub(super) const UPDATED_SETTINGS = "Updated settings", "변경된 설정";
    pub(super) const PREVIOUS_SETTINGS = "Previous settings", "이전 설정";
    pub(super) const PRE_FADER = "Pre-fader", "페이더 전";
    pub(super) const POST_FADER = "Post-fader", "페이더 후";
    pub(super) const PAN_LOCKED = "Pan locked", "팬 연동";
    pub(super) const INDEPENDENT_PAN = "Independent pan", "팬 개별 조정";
    pub(super) const READ_ON = "Read on", "읽기 켜짐";
    pub(super) const READ_OFF = "Read off", "읽기 꺼짐";
    pub(super) const LINEAR = "Linear", "직선";
    pub(super) const SMOOTH = "Smooth", "부드럽게";
    pub(super) const AUTOMATION_POINTS_ONE = "{read} · {points} point", "{read} · 점 {points}개";
    pub(super) const AUTOMATION_POINTS_MANY = "{read} · {points} points", "{read} · 점 {points}개";
    pub(super) const AUTOMATION_CHANGE_ONE =
        "{read} · {points} point · Pulse {pulse}: {value} · {shape}",
        "{read} · 점 {points}개 · {pulse}펄스: {value} · {shape}";
    pub(super) const AUTOMATION_CHANGE_MANY =
        "{read} · {points} points · Pulse {pulse}: {value} · {shape}",
        "{read} · 점 {points}개 · {pulse}펄스: {value} · {shape}";
    pub(super) const PLAY_OVERLAPS = "Play overlaps", "겹친 오디오 함께 재생";
    pub(super) const LAYER = "Layer", "겹침 순서";
    pub(super) const TRACK_TEMPO = "Track tempo mode", "트랙 템포 방식";
    pub(super) const TEMPO_FIXED = "Don’t follow", "고정";
    pub(super) const TEMPO_FOLLOW = "Follow", "시작만 따라가기";
    pub(super) const TEMPO_STRETCH = "Timestretch", "길이도 맞추기";
    pub(super) const FILE_TEMPO = "File tempo", "파일 템포";
    pub(super) const NO_FILE_TEMPO = "No file tempo", "파일 템포 없음";
    pub(super) const DETECTED_BEATS = "Detected beats · {count}", "감지한 박 · {count}개";
    pub(super) const RECORDED_TEMPO = "Recorded tempo map", "녹음 템포 맵";
    pub(super) const RECORDED_ANCHOR =
        "{label} · source {source}s at song {song}s",
        "{label} · 원본 {source}초 = 곡 {song}초";
    pub(super) const STRETCH_NEW_TRACKS =
        "Stretch audio files to song tempo",
        "새 트랙의 오디오를 곡 템포에 맞추기";
    pub(super) const AUDIO_PLACEMENT = "Audio range and speed", "오디오 구간·속도";
    pub(super) const STRETCH_RANGE =
        "“{clip}” would stretch too far. Choose a closer tempo or Follow.",
        "‘{clip}’의 늘임 비율이 범위를 벗어납니다. 더 가까운 템포나 시작만 따라가기를 선택하세요.";
    pub(super) const FIT_AUDIO = "Fit audio to beats", "오디오를 박에 맞추기";
    pub(super) const AUDIO_FITS =
        "Audio fits the bars: it ends at {position}.",
        "오디오를 박에 맞춥니다: {position}에서 끝납니다.";
    pub(super) const TOGGLED_ON = "On", "켜짐";
    pub(super) const TOGGLED_OFF = "Off", "꺼짐";
}

pub(super) const LISTEN_AFTER_PANIC: Message = Message::new(
    "Resume output before listening.",
    "출력을 재개한 뒤 들을 수 있습니다.",
);

pub(super) fn shown(locale: Locale, selection: &str, count: usize) -> String {
    sentence!(locale, SHOWN_SELECTION, selection, count)
}

pub(super) fn shown_count(locale: Locale, count: usize) -> String {
    sentence!(locale, SHOWN_COUNT, count)
}

pub(super) fn conflicts(locale: Locale, count: usize) -> String {
    sentence!(locale, CONFLICTS, count)
}

pub(super) fn incoming(locale: Locale, count: usize) -> String {
    sentence!(locale, INCOMING, count)
}

pub(super) fn undecided(locale: Locale, count: usize) -> String {
    if count == 1 {
        sentence!(locale, UNDECIDED_ONE, count)
    } else {
        sentence!(locale, UNDECIDED_MANY, count)
    }
}

pub(super) fn merge_into(locale: Locale, branch: &str) -> String {
    sentence!(locale, MERGE_INTO, branch)
}

pub(super) fn merge_hint(locale: Locale, current: &str, other: &str) -> String {
    sentence!(locale, MERGE_HINT, current, other)
}

/// Names a group by its most telling row.
pub(super) fn with_count(locale: Locale, title: String, count: usize) -> String {
    if count < 2 {
        return title;
    }
    sentence!(locale, GROUP_CHANGES, title, count)
}

pub(super) fn restored(locale: Locale, branch: &str, count: usize) -> String {
    if count == 1 {
        sentence!(locale, RESTORED_ONE, branch, count)
    } else {
        sentence!(locale, RESTORED_MANY, branch, count)
    }
}

pub(super) fn passage_scope(locale: Locale, source: &str, branch: &str) -> String {
    sentence!(locale, PASSAGE_SCOPE, source, branch)
}

/// Both ranges as bars and elapsed time, each at its own tempo.
pub(super) fn placement(
    locale: Locale,
    source: &SongSnapshot,
    working: &Session,
    placement: &PassagePlacement,
) -> Vec<String> {
    let line = |label: Message, pulses: &Range<u64>, time: &Range<Time>, tempo: &TempoMap| {
        let first = tempo.position(pulses.start).bar();
        let last = tempo.position(pulses.end - 1).bar();
        let clock = messages::mixer::elapsed;
        let (start, end) = (clock(time.start), clock(time.end));
        let bpm = bpm_range(tempo, pulses);
        let label = label.in_locale(locale);
        let bars = if first == last {
            sentence!(locale, PLACEMENT_BARS_ONE, first)
        } else {
            sentence!(locale, PLACEMENT_BARS_MANY, first, last)
        };
        format!("{label}: {bars} · {start}–{end} · {bpm} BPM")
    };
    let (from, to) = (source.tempo(), working.tempo());
    let mut lines = vec![
        line(
            PLACEMENT_FROM,
            &placement.source_pulses,
            &placement.source,
            from,
        ),
        line(
            PLACEMENT_TO,
            &placement.target_pulses,
            &placement.target,
            to,
        ),
    ];
    let (from, to_meters) = (
        meters(from, &placement.source_pulses),
        meters(to, &placement.target_pulses),
    );
    if from != to_meters {
        let names = |meters: &[(u64, u8, u8)]| {
            meters
                .iter()
                .map(|(_, numerator, denominator)| format!("{numerator}/{denominator}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        lines.push(sentence!(
            locale,
            PLACEMENT_METERS,
            source = names(&from),
            target = names(&to_meters),
        ));
    }
    let end = to.position(placement.target_pulses.end);
    if (end.beat(), end.offset()) != (1, 0) {
        let position = position(placement.target.end, to);
        lines.push(sentence!(locale, PLACEMENT_ENDS_INSIDE, position));
    }
    lines
}

/// The slowest and fastest tempo played within `pulses`.
fn bpm_range(tempo: &TempoMap, pulses: &Range<u64>) -> String {
    let edges = [pulses.start, pulses.end - 1].map(|pulse| tempo.bpm_at_pulse(pulse));
    let inner = tempo
        .points()
        .windows(2)
        .filter(|pair| pulses.start < pair[1].pulse() && pair[1].pulse() <= pulses.end)
        .flat_map(|pair| {
            let reached = match pair[0].transition() {
                Transition::Hold => None,
                Transition::Ramp { end, .. } => Some(end.unwrap_or(pair[1].rate())),
                Transition::Section { end, .. } => Some(end),
            };
            let next = (pair[1].pulse() < pulses.end).then(|| pair[1].rate());
            [reached, next]
        })
        .flatten()
        .map(TempoRate::bpm);
    let (low, high) = inner
        .chain(edges)
        .fold((f64::MAX, f64::MIN), |(low, high), bpm| {
            (low.min(bpm), high.max(bpm))
        });
    let (low, high) = (round_bpm(low), round_bpm(high));
    if low == high {
        low.to_string()
    } else {
        format!("{low}–{high}")
    }
}

/// A BPM value at the precision a person can enter.
fn round_bpm(bpm: f64) -> f64 {
    (bpm * 1000.).round() / 1000.
}

/// The first key at which two lists, each strictly ordered by `key`, differ, and how many keys do.
fn differences<T: PartialEq>(a: &[T], b: &[T], key: impl Fn(&T) -> u64) -> (Option<u64>, usize) {
    let (mut i, mut j) = (0, 0);
    let (mut first, mut count) = (None, 0);
    while let Some(at) = a.get(i).into_iter().chain(b.get(j)).map(&key).min() {
        let x = a.get(i).filter(|item| key(item) == at);
        let y = b.get(j).filter(|item| key(item) == at);
        i += usize::from(x.is_some());
        j += usize::from(y.is_some());
        if x != y {
            first.get_or_insert(at);
            count += 1;
        }
    }
    (first, count)
}

/// Where a change to a map or the markers first differs, and how many positions differ.
fn first_difference(change: &MusicChange) -> (Option<u64>, usize) {
    let (Some(before), Some(after)) = (change.before(), change.after()) else {
        return (None, 0);
    };
    match (&before.value, &after.value) {
        (MusicValue::Tempo(a), MusicValue::Tempo(b)) => differences(a, b, |point| point.pulse()),
        (MusicValue::Meter(a), MusicValue::Meter(b)) => differences(a, b, |meter| meter.bar()),
        (MusicValue::Markers(a), MusicValue::Markers(b)) if a.base() == b.base() => {
            differences(a.items(), b.items(), Marker::at)
        }
        _ => (None, 0),
    }
}

/// The place a row names and reveals. A tempo row spans the song, so it narrows to the first
/// point that differs, on `tempo`.
pub(super) fn located(
    change: &MusicChange,
    side: &ChangeSide,
    tempo: &TempoMap,
) -> Option<MusicRange> {
    if change.key() != MusicChangeKey::Tempo {
        return side.range.clone();
    }
    let pulse = first_difference(change).0?;
    let time = tempo.time_at_pulse(pulse).ok()?;
    Some(MusicRange::new(time..time, Some(pulse..pulse)))
}

fn with_more(locale: Locale, value: String, differing: usize) -> String {
    match differing.checked_sub(1) {
        Some(count) if count > 0 => sentence!(locale, MORE_DIFFERENCES, value, count),
        _ => value,
    }
}

/// The time signatures within `pulses`, at their offsets from its start.
fn meters(tempo: &TempoMap, pulses: &Range<u64>) -> Vec<(u64, u8, u8)> {
    let first = tempo.meter_at(pulses.start);
    let mut meters = vec![(0, first.numerator(), first.denominator())];
    for meter in tempo.meters() {
        let Ok(start) = tempo.bar_start(meter.bar()) else {
            continue;
        };
        let signature = (meter.numerator(), meter.denominator());
        if pulses.start < start
            && start < pulses.end
            && meters.last().map(|last| (last.1, last.2)) != Some(signature)
        {
            meters.push((start - pulses.start, signature.0, signature.1));
        }
    }
    meters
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
        sentence!(locale, AUDIO_ENDS_EARLY, position, seconds)
    } else {
        sentence!(locale, AUDIO_ENDS_LATE, position, seconds)
    })
}

pub(super) fn stretch_range(locale: Locale, clip: &str) -> String {
    sentence!(locale, STRETCH_RANGE, clip)
}

/// Where audio stretched over the replaced bars ends.
pub(super) fn audio_fits(locale: Locale, tempo: &TempoMap, placement: &PassagePlacement) -> String {
    let position = position(placement.target.end, tempo);
    sentence!(locale, AUDIO_FITS, position)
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
    sentence!(locale, RESTORE_SCOPE, source, branch)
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
        MusicChangeKind::Added => UNDO_ADDITION,
        MusicChangeKind::Removed => UNDO_REMOVAL,
        MusicChangeKind::Changed => UNDO_CHANGE,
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
        return INCLUDE_ONE.in_locale(locale).into();
    }
    sentence!(locale, INCLUDE_MANY, count)
}

pub(super) fn without_clips(locale: Locale, track: &str, count: usize) -> String {
    if count == 1 {
        sentence!(locale, WITHOUT_CLIPS_ONE, track, count)
    } else {
        sentence!(locale, WITHOUT_CLIPS_MANY, track, count)
    }
}

pub(super) fn needs_track(locale: Locale, track: &str) -> String {
    sentence!(locale, NEEDS_TRACK, track)
}

pub(super) fn needs_return(locale: Locale, track: &str) -> String {
    sentence!(locale, NEEDS_RETURN, track)
}

pub(super) fn needs_group(locale: Locale, track: &str) -> String {
    sentence!(locale, NEEDS_GROUP, track)
}

pub(super) fn needs_sidechain(locale: Locale, track: &str) -> String {
    sentence!(locale, NEEDS_SIDECHAIN, track)
}

pub(super) fn whole_inserts(locale: Locale, track: &str) -> String {
    sentence!(locale, WHOLE_INSERTS, track)
}

pub(super) fn whole_instrument(locale: Locale, track: &str) -> String {
    sentence!(locale, WHOLE_INSTRUMENT, track)
}

pub(super) fn whole_freeze(locale: Locale, track: &str) -> String {
    sentence!(locale, WHOLE_FREEZE, track)
}

pub(super) fn passage_left_out(
    locale: Locale,
    track: &str,
    device: &str,
    parameter: &str,
) -> String {
    sentence!(locale, PASSAGE_LEFT_OUT, track, device, parameter)
}

pub(super) fn whole_send(locale: Locale, source: &str, target: &str) -> String {
    sentence!(locale, WHOLE_SEND, source, target)
}

pub(super) fn needs_clip(locale: Locale, clip: &str) -> String {
    sentence!(locale, NEEDS_CLIP, clip)
}

pub(super) fn needs_contents(locale: Locale, clip: &str) -> String {
    sentence!(locale, NEEDS_CONTENTS, clip)
}

pub(super) fn whole_placement(locale: Locale, clip: &str) -> String {
    sentence!(locale, WHOLE_PLACEMENT, clip)
}

pub(super) fn overlap(locale: Locale, first: &str, second: &str) -> String {
    sentence!(locale, CLIPS_OVERLAP, first, second)
}

pub(super) fn too_many_layers(locale: Locale, track: &str) -> String {
    sentence!(locale, TOO_MANY_LAYERS, track)
}

pub(super) fn outside_source(locale: Locale, clip: &str) -> String {
    sentence!(locale, OUTSIDE_SOURCE, clip)
}

pub(super) fn outside_clip(locale: Locale, clip: &str) -> String {
    sentence!(locale, OUTSIDE_CLIP, clip)
}

pub(super) fn clip_fades(locale: Locale, clip: &str) -> String {
    sentence!(locale, CLIP_FADES_MISFIT, clip)
}

pub(super) fn crossfade(locale: Locale, left: &str, right: &str) -> String {
    sentence!(locale, CROSSFADE_MISFIT, left, right)
}

pub(super) fn render_error(error: AuditionError) -> Notice {
    match error {
        AuditionError::Empty => EMPTY.into(),
        AuditionError::EmptyRange => EMPTY_RANGE.into(),
        AuditionError::Cancelled => CANCELLED.into(),
        _ => Notice::detail(RENDER_FAILED, error.to_string()),
    }
}

pub(super) fn progress(locale: Locale, percent: u8) -> String {
    sentence!(locale, PROGRESS, percent)
}

pub(super) fn position(time: Time, tempo: &TempoMap) -> String {
    messages::transport::loop_position(tempo, tempo.beat_at(time))
}

pub(super) fn range(locale: Locale, range: &Range<Time>, tempo: &TempoMap) -> String {
    let start = position(range.start, tempo);
    let end = position(range.end, tempo);
    let [from, to] = [range.start.seconds(), range.end.seconds()];
    sentence!(
        locale,
        RANGE_TIMES,
        start,
        end,
        from = format_args!("{from:.3}"),
        to = format_args!("{to:.3}"),
    )
}

pub(super) fn listening(locale: Locale, offset_frames: u64, rate_hz: u32) -> String {
    let seconds = offset_frames as f64 / f64::from(rate_hz);
    sentence!(locale, LISTENING_AT, seconds = format_args!("{seconds:.2}"))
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
        Param::Send(..) => SEND_LEVEL,
        Param::SendPan(..) => SEND_PAN,
        Param::Pan(_) => a::PAN,
        Param::ClipGain(_) => a::CLIP_GAIN,
        Param::Velocity(_) => a::VELOCITY,
        Param::Plugin { .. } => AUTOMATION,
        Param::Effect { .. } => INSERT_SETTINGS,
        Param::MasteringTarget => messages::mastering::TARGET,
    }
}

pub(super) fn property(key: MusicChangeKey) -> Message {
    match key {
        MusicChangeKey::Tempo => TEMPO,
        MusicChangeKey::Meter => TIME_SIGNATURE,
        MusicChangeKey::Markers => MARKERS,
        MusicChangeKey::FileTiming(_) => FILE_TEMPO,
        MusicChangeKey::StretchNewTracks => STRETCH_NEW_TRACKS,
        MusicChangeKey::Channel(ChannelId::Mastering, ChannelProperty::Presence) => {
            messages::mastering::MASTERING
        }
        MusicChangeKey::Channel(_, property) => match property {
            ChannelProperty::Presence => TRACK,
            ChannelProperty::Name => NAME,
            ChannelProperty::Instrument => INSTRUMENT,
            ChannelProperty::Order => TRACK_ORDER,
            ChannelProperty::Inserts => messages::mixer::INSERTS,
            ChannelProperty::InsertOrder(_) => INSERT_POSITION,
            ChannelProperty::InsertBypass(_) => messages::mixer::BYPASS,
            ChannelProperty::InsertState(_) => INSERT_SETTINGS,
            ChannelProperty::Sidechain(_) => messages::mixer::SIDECHAIN,
            ChannelProperty::SendMode(_) => SEND_MODE,
            ChannelProperty::Output => messages::mixer::INSPECTOR_OUTPUT,
            ChannelProperty::Value(value) => param(value),
            ChannelProperty::Automation(Param::Gain(_)) => VOLUME_AUTOMATION,
            ChannelProperty::Automation(Param::Pan(_)) => PAN_AUTOMATION,
            ChannelProperty::Automation(_) => AUTOMATION,
            ChannelProperty::Mute => messages::timeline::MUTE,
            ChannelProperty::Solo => messages::timeline::SOLO,
            ChannelProperty::SoloSafe => messages::timeline::SOLO_SAFE,
            ChannelProperty::Active => messages::mastering::APPLY,
            ChannelProperty::Frozen => FREEZE,
            ChannelProperty::PlayOverlaps => PLAY_OVERLAPS,
            ChannelProperty::TempoMode => TRACK_TEMPO,
        },
        MusicChangeKey::Clip(_, property) => match property {
            ClipProperty::Presence => CLIP,
            ClipProperty::Name => NAME,
            ClipProperty::Position => POSITION,
            ClipProperty::Source => SOURCE,
            ClipProperty::Value(value) => param(value),
            ClipProperty::Mute => messages::timeline::MUTE,
            ClipProperty::FadeIn => messages::adjustment::FADE_IN,
            ClipProperty::FadeOut => messages::adjustment::FADE_OUT,
            ClipProperty::Layer => LAYER,
            ClipProperty::Placement => AUDIO_PLACEMENT,
        },
        MusicChangeKey::Crossfade(..) => messages::adjustment::CROSSFADE,
        MusicChangeKey::Take(_, property) => match property {
            TakeProperty::Presence | TakeProperty::Kind => TAKE,
            TakeProperty::Position => POSITION,
            TakeProperty::Source => SOURCE,
            TakeProperty::Gain => messages::adjustment::GAIN,
            TakeProperty::Placement => AUDIO_PLACEMENT,
        },
        MusicChangeKey::Note(_, property) => match property {
            NoteProperty::Presence => NOTE,
            NoteProperty::Position => POSITION,
            NoteProperty::Duration => DURATION,
            NoteProperty::Channel => MIDI_CHANNEL,
            NoteProperty::Pitch => PITCH,
            NoteProperty::Velocity => messages::editor::VELOCITY,
        },
        MusicChangeKey::Cc(_, property) => match property {
            CcProperty::Presence => MIDI_CC,
            CcProperty::Position => POSITION,
            CcProperty::Channel => MIDI_CHANNEL,
            CcProperty::Controller => CC_NUMBER,
            CcProperty::Value => CC_VALUE,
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

/// A tempo point with the shape of its segment. Curves name their bend, and cut curves their
/// slice, so two different ones don't read alike.
fn point_label(locale: Locale, point: Option<&TempoPoint>) -> String {
    let Some(point) = point else {
        return NO_TEMPO_POINT.in_locale(locale).into();
    };
    let bpm = round_bpm(point.rate().bpm());
    let (bend, end, slice) = match point.transition() {
        Transition::Hold => return format!("{bpm} BPM"),
        Transition::Ramp { bend, end } => (bend, end, None),
        Transition::Section {
            bend,
            from_ppb,
            to_ppb,
            end,
        } => (bend, Some(end), Some([from_ppb, to_ppb])),
    };
    let shape = match (
        bend,
        slice.map(|slice| slice.map(|ppb| f64::from(ppb) / 1e7)),
    ) {
        (0, _) => LINEAR.in_locale(locale).to_owned(),
        (_, None) => format!("{} {bend:+}", CURVE.in_locale(locale)),
        (_, Some([from, to])) => {
            format!("{} {bend:+} ({from}–{to}%)", CURVE.in_locale(locale))
        }
    };
    match end {
        Some(end) => format!("{bpm} → {} BPM · {shape}", round_bpm(end.bpm())),
        None => format!("{bpm} BPM · {shape}"),
    }
}

fn meter_label(locale: Locale, meter: Option<&MeterChange>) -> String {
    meter.map_or_else(
        || NO_METER_CHANGE.in_locale(locale).into(),
        |meter| format!("{}/{}", meter.numerator(), meter.denominator()),
    )
}

/// The first tempo point, or else time signature, where `map` differs from `other`.
fn map_difference(locale: Locale, map: &TempoMap, other: &TempoMap) -> Option<String> {
    let (first, differing) = differences(map.points(), other.points(), |point| point.pulse());
    if let Some(pulse) = first {
        let point = map.points().iter().find(|point| point.pulse() == pulse);
        let at = messages::transport::loop_position(map, pulse as f64 / MIDI_PPQ as f64);
        let value = format!("{at} {}", point_label(locale, point));
        return Some(with_more(locale, value, differing));
    }
    let (first, differing) = differences(map.meters(), other.meters(), |meter| meter.bar());
    let bar = first?;
    let meter = map.meters().iter().find(|meter| meter.bar() == bar);
    let value = format!("{bar}.1 {}", meter_label(locale, meter));
    Some(with_more(locale, value, differing))
}

/// Names a file clock. Detected beats and recorded maps are too long to list, so one that
/// differs from `other` of its kind also names the first difference.
fn file_timing_label(
    locale: Locale,
    timing: Option<&FileTiming>,
    other: Option<&FileTiming>,
) -> String {
    match timing {
        None => NO_FILE_TEMPO.in_locale(locale).into(),
        Some(FileTiming::Constant(rate)) => format!("{} BPM", round_bpm(rate.bpm())),
        Some(FileTiming::Grid(beats)) => {
            let count = beats.len();
            let label = sentence!(locale, DETECTED_BEATS, count);
            let Some(FileTiming::Grid(others)) = other else {
                return label;
            };
            let mut differing =
                (0..beats.len().max(others.len())).filter(|&ix| beats.get(ix) != others.get(ix));
            let Some((ix, beat)) = differing.next().and_then(|ix| Some((ix, beats.get(ix)?)))
            else {
                return label;
            };
            let value = format!(
                "{label} · #{} {:.5}s = {}♩",
                ix + 1,
                beat.source().seconds(),
                beat.pulse() as f64 / MIDI_PPQ as f64
            );
            with_more(locale, value, 1 + differing.count())
        }
        Some(FileTiming::Recorded {
            map,
            song_start,
            source_start,
        }) => {
            let mut label = RECORDED_TEMPO.in_locale(locale).to_owned();
            let Some(FileTiming::Recorded {
                map: other_map,
                song_start: other_song,
                source_start: other_source,
            }) = other
            else {
                return label;
            };
            if (song_start, source_start) != (other_song, other_source) {
                let [source, song] = [source_start, song_start].map(|time| time.seconds());
                label = sentence!(
                    locale,
                    RECORDED_ANCHOR,
                    label,
                    source = format_args!("{source:.5}"),
                    song = format_args!("{song:.5}"),
                );
            }
            match map_difference(locale, map, other_map) {
                Some(difference) => format!("{label} · {difference}"),
                None => label,
            }
        }
    }
}

fn placement_label(
    locale: Locale,
    placement: &AudioPlacement,
    other: Option<&AudioPlacement>,
) -> String {
    let source = placement.source();
    let mut label = format!(
        "{:.3}–{:.3}s · {}×",
        source.start.seconds(),
        source.end.seconds(),
        f64::from(placement.speed_ppm()) / 1e6
    );
    if let Some(timing) = placement.take_timing() {
        label.push_str(" · ");
        let other = other.and_then(AudioPlacement::take_timing);
        label.push_str(&file_timing_label(locale, Some(timing), other));
    }
    label
}

fn take_label(locale: Locale, kind: TakeKind) -> &'static str {
    match kind {
        TakeKind::Original => ORIGINAL_TAKE,
        _ => RECORDED_TAKE,
    }
    .in_locale(locale)
}

pub(super) fn value(
    change: &MusicChange,
    side: &ChangeSide,
    tempo: &TempoMap,
    locale: Locale,
) -> String {
    let key = change.key();
    // The other side's value, for what is only told apart by its difference.
    let other = [change.before(), change.after()]
        .into_iter()
        .flatten()
        .map(|other| &other.value)
        .find(|value| **value != side.value);
    match &side.value {
        MusicValue::Tempo(points) => {
            let (first, differing) = first_difference(change);
            let point = first.and_then(|pulse| points.iter().find(|point| point.pulse() == pulse));
            with_more(locale, point_label(locale, point), differing)
        }
        MusicValue::Meter(meters) => {
            let (first, differing) = first_difference(change);
            let meter = first.and_then(|bar| meters.iter().find(|meter| meter.bar() == bar));
            with_more(locale, meter_label(locale, meter), differing)
        }
        MusicValue::Markers(markers) => {
            let (first, differing) = first_difference(change);
            let Some(at) = first else {
                // Only the time base differs.
                let base = match markers.base() {
                    MarkerBase::Musical => MARKERS_AT_BARS,
                    MarkerBase::Seconds => MARKERS_AT_TIMES,
                };
                return base.in_locale(locale).into();
            };
            let value = markers
                .items()
                .iter()
                .find(|marker| marker.at() == at)
                .map_or_else(
                    || NO_MARKER.in_locale(locale).to_owned(),
                    |marker| marker.name().to_owned(),
                );
            with_more(locale, value, differing)
        }
        MusicValue::Channel { name, .. }
        | MusicValue::Clip { name, .. }
        | MusicValue::Name(name) => name.to_string(),
        MusicValue::Instrument {
            name,
            state_changed,
        } => {
            let change = if *state_changed {
                INSTRUMENT_SETTINGS_CHANGED
            } else {
                INSTRUMENT_CHANGED
            };
            format!(
                "{} · {}",
                name.as_deref().unwrap_or("—"),
                change.in_locale(locale)
            )
        }
        MusicValue::Output { target, name } => match target {
            ChannelId::Master => messages::mixer::MASTER.in_locale(locale).into(),
            _ => name.to_string(),
        },
        MusicValue::Sidechain {
            name,
            source,
            source_name,
        } => {
            let source = match (source, source_name) {
                (_, Some(source_name)) => source_name.as_ref(),
                (Some(_), None) => messages::mixer::MISSING_SOURCE.in_locale(locale),
                (None, None) => messages::mixer::SIDECHAIN_NONE.in_locale(locale),
            };
            format!("{name}: {source}")
        }
        MusicValue::Frozen { instrument, .. } => {
            let frozen = if *instrument {
                FROZEN_INSTRUMENT
            } else {
                FROZEN_AUDIO
            };
            frozen.in_locale(locale).into()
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
                UPDATED_SETTINGS
            } else {
                PREVIOUS_SETTINGS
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
                PRE_FADER
            } else {
                POST_FADER
            }
            .in_locale(locale);
            let pan = if mode.pan_locked {
                PAN_LOCKED
            } else {
                INDEPENDENT_PAN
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
            MusicChangeKey::Channel(_, ChannelProperty::Value(param @ Param::MasteringTarget)) => {
                crate::adjustment::readout_text(param, *value, true)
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
            plugin,
        } => {
            let read = if *enabled { READ_ON } else { READ_OFF }.in_locale(locale);
            let text = if let Some(point) = changed {
                let pulse = point.pulse();
                let value = if let Some(plugin) = plugin {
                    messages::timeline::plugin_amount(&plugin.parameter, point.value())
                } else if matches!(
                    key,
                    MusicChangeKey::Channel(_, ChannelProperty::Automation(Param::Pan(_)))
                ) {
                    format!("{:+.0}", point.value())
                } else {
                    messages::comparison::db(point.value())
                };
                let shape = match point.interpolation() {
                    Interpolation::Linear => LINEAR,
                    Interpolation::Smooth => SMOOTH,
                }
                .in_locale(locale);
                if *points == 1 {
                    sentence!(
                        locale,
                        AUTOMATION_CHANGE_ONE,
                        read,
                        points,
                        pulse,
                        value,
                        shape
                    )
                } else {
                    sentence!(
                        locale,
                        AUTOMATION_CHANGE_MANY,
                        read,
                        points,
                        pulse,
                        value,
                        shape
                    )
                }
            } else if *points == 1 {
                sentence!(locale, AUTOMATION_POINTS_ONE, read, points)
            } else {
                sentence!(locale, AUTOMATION_POINTS_MANY, read, points)
            };
            match plugin {
                Some(plugin) => {
                    format!("{}: {} · {text}", plugin.device, plugin.parameter.name())
                }
                None => text,
            }
        }
        MusicValue::Toggle(on) => if *on { TOGGLED_ON } else { TOGGLED_OFF }
            .in_locale(locale)
            .into(),
        MusicValue::TempoMode(mode) => match mode {
            AudioTempo::Fixed => TEMPO_FIXED,
            AudioTempo::Follow => TEMPO_FOLLOW,
            AudioTempo::Stretch => TEMPO_STRETCH,
        }
        .in_locale(locale)
        .into(),
        MusicValue::FileTiming(timing) => {
            let other = match other {
                Some(MusicValue::FileTiming(other)) => other.as_ref(),
                _ => None,
            };
            file_timing_label(locale, timing.as_ref(), other)
        }
        MusicValue::Placement(placement) => {
            let other = match other {
                Some(MusicValue::Placement(other)) => Some(other),
                _ => None,
            };
            placement_label(locale, placement, other)
        }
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
        MusicValue::Layer(layer) => layer.to_string(),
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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use foil_project::session::timing::BeatAnchor;

    use super::*;

    fn rate(bpm: f64) -> TempoRate {
        TempoRate::from_bpm(bpm).unwrap()
    }

    #[test]
    fn tempo_map_review_compare_labels_separate_bends_and_sections() {
        let ramp = |bend| Transition::Ramp {
            bend,
            end: Some(rate(60.)),
        };
        let section = |from_ppb, to_ppb| Transition::Section {
            bend: 30,
            from_ppb,
            to_ppb,
            end: rate(60.),
        };
        let labels = [
            ramp(0),
            ramp(30),
            ramp(-30),
            ramp(70),
            section(0, 500_000_000),
            section(500_000_000, 1_000_000_000),
        ]
        .map(|transition| {
            let point = TempoPoint::new(0, rate(120.), transition);
            point_label(Locale::En, Some(&point))
        });
        let distinct: HashSet<_> = labels.iter().collect();
        assert_eq!(distinct.len(), labels.len(), "{labels:?}");
    }

    #[test]
    fn tempo_map_review_compare_labels_separate_file_clocks() {
        let grid = |ticks| {
            FileTiming::Grid(
                [
                    BeatAnchor::new(Time::ZERO, 0),
                    BeatAnchor::new(Time::from_ticks(ticks), MIDI_PPQ),
                ]
                .into(),
            )
        };
        let recorded = |bpm, ticks| FileTiming::Recorded {
            map: TempoMap::new(
                vec![TempoPoint::new(0, rate(bpm), Transition::Hold)],
                vec![MeterChange::new(1, 4, 4).unwrap()],
            )
            .unwrap(),
            song_start: Time::from_ticks(ticks),
            source_start: Time::ZERO,
        };
        for (before, after) in [
            (grid(14_112_000), grid(28_224_000)),
            (recorded(120., 0), recorded(90., 0)),
            (recorded(120., 0), recorded(120., 28_224_000)),
        ] {
            let label = |timing, other| file_timing_label(Locale::En, Some(timing), Some(other));
            assert_ne!(label(&before, &after), label(&after, &before));
        }
    }
}
