use super::{Locale, Message, catalog, display_path, sentence};

use std::{path::Path, time::Duration};

use foil_project::session::ChannelId;

use super::transport::elapsed_time;

catalog! { "recording":
    pub(crate) const RECOVERY_TITLE = "Recover an interrupted recording?", "중단된 녹음을 복구할까요?";
    pub(crate) const RECOVERY_FAILED = "Recording couldn’t be recovered", "녹음을 복구하지 못했습니다";
    pub(crate) const RECOVER = "Recover recording…", "녹음 복구…";
    pub(crate) const LATER = "Later", "나중에";
    pub(crate) const RETRY = "Retry recovery", "복구 다시 시도";
    pub(crate) const RECOVERING = "Recovering recording…", "녹음 복구 중…";
    pub(crate) const OPEN_COPY =
        "The recording opens as a new unsaved project.",
        "녹음은 저장되지 않은 새 프로젝트로 열립니다.";
    pub(crate) const NOT_INSPECTED = "Preserved duration unavailable", "보존된 길이를 확인할 수 없음";
    pub(crate) const CANCELED =
        "Recovery was canceled. The current project was not replaced.",
        "복구를 취소했습니다. 현재 프로젝트는 바뀌지 않았습니다.";
    pub(crate) const CHANGED =
        "The current project changed while recovery was running.",
        "복구 중에 현재 프로젝트가 변경되었습니다.";
    pub(crate) const NOT_FOUND =
        "The recording is no longer available for recovery. It may be open in another Foil window.",
        "복구할 수 있는 녹음이 없습니다.";
    pub(crate) const NO_RECOVERY_FOLDER =
        "Foil’s recovery folder is unavailable.",
        "Foil 복구 폴더를 사용할 수 없습니다.";
    pub(crate) const SNAPSHOT_PROTECTED =
        "An existing unsaved project recovery could not be moved aside. Keep that recovery file somewhere safe before retrying.",
        "저장되지 않은 기존 프로젝트의 복구 파일을 옮기지 못했습니다. 파일을 안전한 곳에 보관한 뒤 다시 시도하세요.";
    pub(crate) const ADD_TRACK = "Add audio track", "오디오 트랙 추가";
    pub(crate) const SETUP = "Recording setup…", "녹음 설정…";
    pub(crate) const SETUP_TITLE = "Recording setup", "녹음 설정";
    pub(crate) const APPLY = "Apply", "적용";
    pub(crate) const CANCEL = "Cancel", "취소";
    pub(crate) const ARM_FIRST = "Arm a track before recording.", "녹음할 트랙을 준비하세요.";
    pub(crate) const OUTPUT_FIRST =
        "Choose a supported rate in Audio output…",
        "오디오 출력에서 지원되는 샘플 레이트를 선택하세요.";
    pub(crate) const SAVE_PENDING = "Save pending", "저장 대기 중";
    pub(crate) const COMMON_RANGE =
        "Only the range recorded by both inputs was applied. The full recordings are preserved.",
        "두 입력에 모두 녹음된 구간만 적용했습니다. 전체 녹음은 보존되어 있습니다.";
    pub(crate) const NO_COMMON_RANGE =
        "The inputs did not record a common range. Their original recordings are preserved.",
        "두 입력에 공통으로 녹음된 구간이 없습니다. 각 입력의 원본은 보존되어 있습니다.";
    pub(crate) const RESULT_CHANGED =
        "The project changed before the recording could be applied.",
        "녹음 후 프로젝트가 변경되었습니다. 원본은 복구 폴더에 남아 있습니다.";
    pub(crate) const NO_INPUT =
        "Select an input device, then choose a route for each track.",
        "입력 장치를 선택한 뒤 트랙별 입력 경로를 지정하세요.";
    pub(crate) const REFRESH = "Refresh inputs", "입력 목록 새로 고침";
    pub(crate) const INVALID_POSITION =
        "Enter a position as bar.beat.subdivision, with subdivision 1–4 (for example, 1.1.1).",
        "위치를 마디.박.세분(1~4) 형식으로 입력하세요(예: 1.1.1).";
    pub(crate) const NO_ROUTE = "None", "없음";
    pub(crate) const DONE = "Done", "완료";
    pub(crate) const INPUT_DEVICE = "Input device", "입력 장치";
    pub(crate) const CHANNELS = "Channels", "채널";
    pub(crate) const TRACK = "Track", "트랙";
    pub(crate) const NO_TRACKS = "No audio tracks", "오디오 트랙 없음";
    pub(crate) const INPUT_ROUTE = "Input route", "입력 경로";
    pub(crate) const OFFSET = "Offset (frames)", "오프셋 (프레임)";
    pub(crate) const COUNT_IN = "Count-in", "카운트인";
    pub(crate) const LOOP = "Loop takes", "루프 테이크";
    pub(crate) const PUNCH = "Punch in/out", "펀치 인/아웃";
    pub(crate) const PREPARING = "Preparing", "준비 중";
    pub(crate) const WAITING_FOR_PUNCH = "Waiting for punch", "펀치 대기 중";
    pub(crate) const FINISHING = "Finishing", "마무리 중";
    pub(crate) const FROM = "From", "시작";
    pub(crate) const TO = "To", "끝";
    pub(crate) const INVALID_OFFSET = "Enter an offset in whole frames.", "오프셋을 정수 프레임으로 입력하세요.";
    pub(crate) const UNSUPPORTED_INPUT_RATE =
        "No configuration at the output rate",
        "출력 샘플 레이트에서 사용할 수 있는 설정 없음";
    pub(crate) const INPUT_ERROR =
        "Check the input device and choose Refresh inputs before retrying.",
        "입력 장치를 확인한 뒤 입력 목록 새로 고침을 눌러 다시 시도하세요.";
    pub(crate) const SNAPSHOT_UNCONFIRMED =
        "Could not confirm the recording recovery snapshot.",
        "녹음 복구 사본을 확인하지 못했습니다.";
    pub(crate) const USE_SELECTION = "Use selection", "선택 범위 사용";
    pub(crate) const RECORDING_INPUT = "Recording input", "녹음 입력";
    pub(crate) const RECORDED_INPUT = "Recorded input", "녹음된 입력";
    pub(crate) const MIDI_INPUT = "MIDI input", "MIDI 입력";
    pub(crate) const MIDI_KEYBOARD = "Computer keyboard", "컴퓨터 키보드";
    pub(crate) const MIDI_PORT = "MIDI port", "MIDI 포트";
    pub(crate) const MIDI_NO_PORTS = "No MIDI ports found", "MIDI 포트 없음";
    pub(crate) const MIDI_SELECT_PORT = "Select a MIDI port", "MIDI 포트 선택";
    pub(crate) const MIDI_SELECT_INPUT = "Select a MIDI input", "MIDI 입력 선택";
    pub(crate) const MIDI_ALL = "All", "전체";
    pub(crate) const MIDI_CHANNEL = "MIDI channel", "MIDI 채널";
    pub(crate) const MIDI_NORMAL_MODE = "Linear recording", "일반 녹음";
    pub(crate) const MIDI_LOOP_MODE = "Loop recording", "루프 녹음";
    pub(crate) const MIDI_MERGE = "Merge", "병합";
    pub(crate) const MIDI_TAKES = "Takes", "테이크";
    pub(crate) const MIDI_REPLACE = "Replace", "교체";
    pub(crate) const MIDI_PORT_LOST =
        "The MIDI port is unavailable. Refresh inputs and reselect the port.",
        "MIDI 포트를 사용할 수 없습니다. 입력 목록을 새로 고친 뒤 포트를 다시 선택하세요.";
    pub(crate) const MIDI_CONNECTING = "Connecting to MIDI input…", "MIDI 입력 연결 중…";
    pub(crate) const MIDI_TIMING_ESTIMATED = "MIDI timing is estimated", "MIDI 입력 시각은 추정값입니다";
    pub(crate) const MIDI_VELOCITY = "Key velocity", "건반 벨로시티";
    pub(crate) const MIDI_INVALID_VELOCITY =
        "Enter a key velocity from 1 to 127.",
        "건반 벨로시티를 1에서 127 사이로 입력하세요.";
    pub(crate) const MIDI_PLAY_KEYS = "Play keys", "건반 연주";
    pub(crate) const MIDI_STOP_KEYS = "Stop playing keys", "건반 연주 끄기";
    pub(crate) const MIDI_KEYS_HINT =
        "A W S E D F T G Y H U J K · Z/X change octave",
        "A W S E D F T G Y H U J K · Z/X로 옥타브 이동";
    pub(crate) const MIDI_INPUT_ERROR =
        "Couldn’t use the MIDI input. Check Recording setup.",
        "MIDI 입력을 사용할 수 없습니다. 녹음 설정을 확인하세요.";
    const COUNT_IN_OFF = "Off", "꺼짐";
    const COUNT_IN_ONE_BAR = "1 bar", "1마디";
    const COUNT_IN_TWO_BARS = "2 bars", "2마디";
    const MIDI_EVENTS_LOST = "MIDI events lost: {events}", "누락된 MIDI 이벤트: {events}개";
    const MIDI_SUMMARY = "MIDI: {source} · {mode}", "MIDI: {source} · {mode}";
    const KEPT_RANGE =
        "Kept range: {from}–{to} · Passes: {passes}",
        "보존 구간: {from}–{to} · 패스 {passes}회";
    const COUNT_IN_REMAINING = "Count-in {beats}", "카운트인 {beats}박";
    const LATENCY_ESTIMATED = "{ms} ms (estimated)", "{ms} ms (추정)";
    const LATENCY = "{rate} · Input {input} · Output {output}", "{rate} · 입력 {input} · 출력 {output}";
    const INPUT_PEAK = "In {db}", "입력 {db}";
    const INPUT_PEAK_SILENT = "In −∞", "입력 −∞";
    const INPUT_OVERLOADS =
        "{peak} dBFS · {track} · {overloads} input overloads",
        "{peak} dBFS · {track} · 입력 과부하 {overloads}회";
    const PASS_FAILED =
        "Could not apply take {take} ({applied} applied, {remaining} remaining)",
        "테이크 {take}을 적용하지 못했습니다 ({applied}개 적용, {remaining}개 남음)";
    const OFFSET_HINT =
        "Positive moves the recording earlier; up to one second either way.",
        "양수는 녹음을 앞당깁니다. 앞뒤로 최대 1초까지 조정할 수 있습니다.";
    const OFFSET_HINT_FRAMES =
        "Positive moves the recording earlier (−{rate} to +{rate} frames).",
        "양수는 녹음을 앞당깁니다 (−{rate}~+{rate}프레임).";
    const DESTINATION = "Recordings go to:\n{path}", "녹음 저장 위치:\n{path}";
    const BLOCK_FRAMES = "{frames} frames", "{frames}프레임";
    const INPUT_SIGNAL =
        "Input block: {block} · xruns: {xruns} · monitor drops: {dropped} frames / {underruns} underruns · recording losses: {losses}",
        "입력 블록: {block} · 버퍼 오류: {xruns}회 · 모니터 손실: {dropped}프레임 / 언더런 {underruns}회 · 녹음 손실: {losses}";
    const MONO = "Mono {channel}", "모노 {channel}";
    const STEREO = "Stereo {left}–{right}", "스테레오 {left}–{right}";
    const AUDIO_TRACK_ID = "Audio track {id}", "오디오 트랙 {id}";
    const TRACK_NAMES = "Tracks: {names}", "트랙: {names}";
    const PRESERVED_LENGTH =
        "Preserved: {elapsed} · {frames} frames",
        "보존된 길이: {elapsed} · {frames}프레임";
    const ORIGINAL_FOLDER = "Original recording folder:\n{path}", "원본 녹음 폴더:\n{path}";
    const SNAPSHOT_WRITE_FAILED =
        "Could not write the recovered project to {path}: {error}",
        "복구한 프로젝트를 {path}에 저장하지 못했습니다.\n{error}";
    const RECOVERY_UNFINISHED =
        "The recovered project is preserved at {path}, but Foil could not finish recovery: {error}",
        "복구한 프로젝트를 {path}에 보존했지만 복구를 마치지 못했습니다.\n{error}";
    const ORIGINALS_STAY =
        "{detail}\n\nOriginal recordings will stay in:\n{path}",
        "{detail}\n\n원본 녹음을 보존할 위치:\n{path}";
}

pub(crate) const STOP_FIRST: Message =
    Message::new("Stop recording first.", "녹음을 먼저 멈추세요.");
pub(crate) const STOP_PLAYBACK: Message = Message::new(
    "Stop playback before recording.",
    "녹음하기 전에 재생을 멈추세요.",
);
pub(crate) const STOP_SETUP: Message = Message::new(
    "Stop playback before changing the recording setup.",
    "녹음 설정을 바꾸기 전에 재생을 멈추세요.",
);
pub(crate) const BUSY: Message = Message::new(
    "Finish the current operation before recording.",
    "현재 작업을 마친 뒤 녹음하세요.",
);
pub(crate) const PREVIEW: Message = Message::new(
    "Use headphones to avoid feedback.",
    "피드백을 방지하려면 헤드폰을 사용하세요.",
);
pub(crate) const ENABLE_MONITOR: Message = Message::new("Enable monitoring", "모니터링 켜기");
pub(crate) const MONITORING: Message = Message::new("Monitoring", "모니터링 중");
pub(crate) const PERMISSION_READY: Message = Message::new(
    "Microphone access is ready. Press Record or Monitor again to continue.",
    "마이크 사용을 허용했습니다. 다시 녹음을 시작하세요.",
);
pub(crate) const ACCESS_INTERRUPTED: Message = Message::new(
    "Microphone access could not be checked. Try again.",
    "마이크 접근을 확인하지 못했습니다. 다시 시도하세요.",
);
pub(crate) const STOPPED: Message = Message::new("Recording stopped", "녹음이 중지됨");
pub(crate) const STOP_DETAILS: Message = Message::new("Recording stopped…", "녹음이 중지됨…");
pub(crate) const MICROPHONE_ACCESS: Message = Message::new("Microphone access", "마이크 접근");
pub(crate) const FINISH_ERROR: Message = Message::new(
    "Couldn’t finish recording. Check the preserved files before retrying.",
    "녹음을 마무리하지 못했습니다. 다시 시도하기 전에 보존된 파일을 확인하세요.",
);
pub(crate) const RECORD_SHORTCUT: Message = Message::new("Record (R)", "녹음 (R)");
pub(crate) const MIDI_ARM_COMMAND: Message =
    Message::new("Arm selected track (R)", "선택 트랙 녹음 준비 (R)");
pub(crate) const MIDI_MONITOR_COMMAND: Message =
    Message::new("Monitor selected track (I)", "선택 트랙 입력 듣기 (I)");

pub(crate) const COUNT_IN_OPTIONS: [Message; 3] =
    [COUNT_IN_OFF, COUNT_IN_ONE_BAR, COUNT_IN_TWO_BARS];

pub(crate) fn midi_dropped(locale: Locale, events: u64) -> String {
    sentence!(locale, MIDI_EVENTS_LOST, events)
}

pub(crate) const fn midi_mode(mode: foil_project::session::midi::MidiRecordMode) -> Message {
    use foil_project::session::midi::MidiRecordMode::{Merge, Replace, Takes};
    match mode {
        Merge => MIDI_MERGE,
        Takes => MIDI_TAKES,
        Replace => MIDI_REPLACE,
    }
}

pub(crate) fn midi_source(locale: Locale, source: &foil_audio::MidiInputSource) -> &str {
    match source {
        foil_audio::MidiInputSource::ComputerKeyboard => MIDI_KEYBOARD.in_locale(locale),
        foil_audio::MidiInputSource::Port(port) => &port.name,
    }
}

pub(crate) fn midi_summary(
    locale: Locale,
    source: &foil_audio::MidiInputSource,
    mode: foil_project::session::midi::MidiRecordMode,
) -> String {
    let source = midi_source(locale, source);
    let mode = midi_mode(mode).in_locale(locale);
    sentence!(locale, MIDI_SUMMARY, source, mode)
}

pub(crate) fn midi_preserved(locale: Locale, from: &str, to: &str, passes: usize) -> String {
    sentence!(locale, KEPT_RANGE, from, to, passes)
}

pub(crate) fn count_in_remaining(locale: Locale, beats: u8) -> String {
    sentence!(locale, COUNT_IN_REMAINING, beats)
}

pub(crate) fn recording_take(locale: Locale, pass: u64) -> String {
    sentence!(locale, "Recording · Take {pass}", "녹음 중 · 테이크 {pass}")
}

pub(crate) fn input_latency(
    locale: Locale,
    status: &foil_audio::EngineStatus,
    rate_hz: u32,
) -> String {
    let latency = |value: Option<Duration>, estimated| {
        value.map_or_else(
            || super::output::UNAVAILABLE.in_locale(locale).to_owned(),
            |value| {
                let ms = value.as_secs_f64() * 1000.;
                if estimated {
                    sentence!(locale, LATENCY_ESTIMATED, ms = format_args!("{ms:.1}"))
                } else {
                    format!("{ms:.1} ms")
                }
            },
        )
    };
    sentence!(
        locale,
        LATENCY,
        rate = super::output::rate(rate_hz),
        input = latency(status.input_latency, status.input_timing_estimated),
        output = latency(status.estimated_latency, true)
    )
}

pub(crate) fn track_toggle(locale: Locale, label: &str, track: &str, enabled: bool) -> String {
    let state = if enabled {
        Message::new("On", "켜짐").in_locale(locale)
    } else {
        Message::new("Off", "꺼짐").in_locale(locale)
    };
    format!("{label} · {track} · {state}")
}

pub(crate) fn input_peak(locale: Locale, db: f32) -> String {
    if db.is_finite() {
        sentence!(locale, INPUT_PEAK, db = format_args!("{db:.0}"))
    } else {
        INPUT_PEAK_SILENT.in_locale(locale).to_owned()
    }
}

pub(crate) fn input_peak_description(
    locale: Locale,
    peak: &str,
    track: &str,
    overloads: u64,
) -> String {
    sentence!(locale, INPUT_OVERLOADS, peak, track, overloads)
}

pub(crate) fn pass_failure(locale: Locale, applied: usize, total: usize) -> String {
    sentence!(
        locale,
        PASS_FAILED,
        take = applied + 1,
        applied,
        remaining = total - applied
    )
}

pub(crate) fn offset_hint(locale: Locale, rate: Option<u32>) -> String {
    rate.map_or_else(
        || OFFSET_HINT.in_locale(locale).to_owned(),
        |rate| sentence!(locale, OFFSET_HINT_FRAMES, rate),
    )
}

pub(crate) fn destination(locale: Locale, path: &Path) -> String {
    sentence!(locale, DESTINATION, path = display_path(path))
}

pub(crate) fn input_signal(locale: Locale, status: &foil_audio::EngineStatus) -> String {
    let block = status.observed_input_block_frames.map_or_else(
        || "—".to_owned(),
        |frames| sentence!(locale, BLOCK_FRAMES, frames),
    );
    sentence!(
        locale,
        INPUT_SIGNAL,
        block,
        xruns = status.input_xruns,
        dropped = status.monitor_dropped_frames,
        underruns = status.monitor_underruns,
        losses = status.recording_losses
    )
}

pub(crate) fn route(locale: Locale, route: foil_audio::InputRoute) -> String {
    match route {
        foil_audio::InputRoute::Mono(channel) => {
            sentence!(locale, MONO, channel = u32::from(channel) + 1)
        }
        foil_audio::InputRoute::Stereo(left, right) => {
            sentence!(
                locale,
                STEREO,
                left = u32::from(left) + 1,
                right = u32::from(right) + 1
            )
        }
    }
}

pub(crate) fn track_id(locale: Locale, id: ChannelId) -> String {
    match id {
        ChannelId::Track(id) => sentence!(locale, AUDIO_TRACK_ID, id),
        id => format!("{id:?}"),
    }
}

pub(crate) fn tracks(locale: Locale, names: &[String]) -> String {
    sentence!(locale, TRACK_NAMES, names = names.join(", "))
}

pub(crate) fn preserved(locale: Locale, frames: u64, rate_hz: u32) -> String {
    let elapsed = elapsed_time(Duration::from_millis(frames * 1000 / u64::from(rate_hz)));
    sentence!(locale, PRESERVED_LENGTH, elapsed, frames)
}

pub(crate) fn original_location(locale: Locale, path: &Path) -> String {
    sentence!(locale, ORIGINAL_FOLDER, path = display_path(path))
}

pub(crate) fn snapshot_error(
    locale: Locale,
    path: &Path,
    error: &impl std::fmt::Display,
) -> String {
    sentence!(
        locale,
        SNAPSHOT_WRITE_FAILED,
        path = display_path(path),
        error
    )
}

pub(crate) fn release_error(locale: Locale, path: &Path, error: &impl std::fmt::Display) -> String {
    sentence!(
        locale,
        RECOVERY_UNFINISHED,
        path = display_path(path),
        error
    )
}

pub(crate) fn end_reason(end: &foil_audio::recording::RecordingEnd) -> super::Notice {
    use super::Notice;
    use foil_audio::recording::RecordingEnd;
    match end {
        RecordingEnd::Stopped => STOPPED.into(),
        RecordingEnd::ScheduleEnded => Message::new("Punch complete", "펀치 녹음 완료").into(),
        RecordingEnd::SizeLimitReached => {
            Message::new("WAV size limit reached", "WAV 크기 한도에 도달했습니다").into()
        }
        RecordingEnd::Panic => Message::new(
            "Output was muted by Panic.",
            "긴급 음소거로 출력이 중지되었습니다.",
        )
        .into(),
        RecordingEnd::Shutdown => {
            Message::new("The audio project closed.", "오디오 프로젝트가 닫혔습니다.").into()
        }
        _ => Notice::detail(FINISH_ERROR, end),
    }
}

pub(crate) fn archive_reminder(locale: Locale, detail: &str, path: &Path) -> String {
    sentence!(locale, ORIGINALS_STAY, detail, path = display_path(path))
}
