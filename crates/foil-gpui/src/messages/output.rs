use super::{Locale, Message, sentence};

use foil_audio::{BufferChoice, EngineStatus, MonitoringMode, PlaybackState};

pub(crate) const OPEN: Message = Message::new("Audio output…", "오디오 출력…");
pub(crate) const TITLE: Message = Message::new("Audio output", "오디오 출력");
pub(crate) const DEVICE: Message = Message::new("Playback device", "재생 장치");
pub(crate) const RATE: Message = Message::new("Sample rate", "샘플 레이트");
pub(crate) const BUFFER: Message = Message::new("Device buffer size", "장치 버퍼 사이즈");
pub(crate) const PROCESSING: Message = Message::new("Processing", "프로세싱");
pub(crate) const PROCESS_BLOCK: Message = Message::new("Process block", "처리 블록");
pub(crate) const MONITOR_MODE: Message = Message::new("Monitoring", "모니터링");
pub(crate) const NATIVE_INSTRUMENTS: Message =
    Message::new("Low-latency instruments", "악기 저지연 모니터링");
pub(crate) const DIRECT_NEEDS_MONITOR: Message = Message::new(
    "Enable a track monitor before switching monitoring mode.",
    "모니터링 방식을 전환하려면 트랙 모니터를 먼저 켜세요.",
);
pub(crate) const DIRECT_NEEDS_BLOCK: Message = Message::new(
    "Native Direct needs a process block larger than the device block.",
    "네이티브 직접 모니터링에는 장치 블록보다 큰 처리 블록이 필요합니다.",
);
pub(crate) const HARDWARE_UNAVAILABLE: Message = Message::new(
    "Hardware Direct unavailable",
    "하드웨어 직접 모니터링 사용 불가",
);
pub(crate) const EFFECTS: Message = Message::new("Audio Unit processing", "Audio Unit 처리");

pub(crate) fn monitor_mode(locale: Locale, mode: MonitoringMode) -> &'static str {
    match mode {
        MonitoringMode::Standard => Message::new("Standard", "표준"),
        MonitoringMode::NativeDirect => Message::new("Native Direct", "네이티브 직접 모니터링"),
        MonitoringMode::HardwareDirect => Message::new("Hardware Direct", "하드웨어 직접 모니터링"),
    }
    .in_locale(locale)
}

pub(crate) fn effect_delay(locale: Locale, frames: u64) -> String {
    sentence!(
        locale,
        "Playback effect delay: {frames} frames",
        "재생 효과 지연: {frames}프레임"
    )
}
pub(crate) const REFRESH: Message = Message::new("Refresh", "새로 고침");
pub(crate) const RETRY: Message = Message::new("Retry", "다시 시도");
pub(crate) const DETAILS: Message = Message::new("Show details", "상세 보기");
pub(crate) const HIDE_DETAILS: Message = Message::new("Hide details", "상세 숨기기");
pub(crate) const UNAVAILABLE: Message = Message::new("Unavailable", "사용할 수 없음");
pub(crate) const UNCONNECTED: Message = Message::new("No output connected", "연결된 출력 없음");
pub(crate) const SELECT_DEVICE: Message = Message::new("Select a device", "장치 선택");
pub(crate) const NO_DEVICES: Message = Message::new(
    "No audio outputs found. Connect an output and refresh the device list.",
    "지원되는 스테레오 출력이 없습니다. 장치를 연결하고 새로 고침을 누르세요.",
);
pub(crate) const REFRESHING: Message =
    Message::new("Refreshing audio outputs…", "오디오 출력 목록 갱신 중…");
pub(crate) const APPLYING: Message = Message::new("Applying audio output…", "오디오 출력 적용 중…");
pub(crate) const APPLY_STOPS: Message = Message::new(
    "Changing the output stops playback. Press Play to start again.",
    "새 출력을 적용하면 재생이 멈춥니다. 적용 후 다시 재생하세요.",
);
pub(crate) const FAULT: Message =
    Message::new("Audio output needs attention", "오디오 출력을 확인하세요");
pub(crate) const PANIC: Message = Message::new("Panic", "긴급 음소거");
pub(crate) const PANIC_SHORTCUT: Message = Message::new(
    "Mute audio output immediately (Ctrl+Shift+.)",
    "오디오 출력 즉시 음소거 (Ctrl+Shift+.)",
);
pub(crate) const MUTED: Message = Message::new("Output muted", "출력 음소거됨");
pub(crate) const RESUME: Message = Message::new("Resume output", "출력 재개");

pub(crate) fn state(locale: Locale, state: PlaybackState) -> &'static str {
    match state {
        PlaybackState::Stopped => Message::new("Stopped", "정지").in_locale(locale),
        PlaybackState::Opening => {
            Message::new("Opening output…", "출력 여는 중…").in_locale(locale)
        }
        PlaybackState::Buffering => Message::new("Buffering…", "버퍼링 중…").in_locale(locale),
        PlaybackState::Playing => Message::new("Playing", "재생 중").in_locale(locale),
        PlaybackState::Ended => Message::new("At project end", "프로젝트 끝").in_locale(locale),
        PlaybackState::Fault => FAULT.in_locale(locale),
    }
}

pub(crate) fn rate(hz: u32) -> String {
    format!("{} kHz", f64::from(hz) / 1000.)
}

pub(crate) fn buffer(locale: Locale, choice: BufferChoice) -> String {
    match choice {
        BufferChoice::Default => Message::new("Device default", "장치 기본값")
            .in_locale(locale)
            .into(),
        BufferChoice::Fixed(frames) => sentence!(locale, "{frames} frames", "{frames}프레임"),
    }
}

pub(crate) fn summary(locale: Locale, status: &EngineStatus, has_error: bool) -> String {
    if status.panic_latched {
        return MUTED.in_locale(locale).into();
    }
    if has_error {
        return FAULT.in_locale(locale).into();
    }
    let state = state(locale, status.state);
    let Some(actual) = &status.actual else {
        return state.into();
    };
    let device = status.catalog.label(&actual.choice.id);
    let block = status.observed_block_frames.map_or_else(
        || UNAVAILABLE.in_locale(locale).to_owned(),
        |frames| sentence!(locale, "{frames} frames", "{frames}프레임"),
    );
    sentence!(
        locale,
        "{state} · {} · {} · {block} · {} dropouts",
        "{state} · {} · {} · {block} · 끊김 {}회",
        device.as_deref().unwrap_or(UNAVAILABLE.in_locale(locale)),
        rate(actual.choice.rate_hz),
        status.dropouts
    )
}

pub(crate) const ACTIVE_OUTPUT: Message = Message::new("Active output", "활성 출력");
pub(crate) const MEASURED_BLOCK: Message = Message::new("Measured block", "측정 블록");
pub(crate) const ESTIMATED_BLOCK: Message = Message::new("Estimated block", "추정 블록");
pub(crate) const INPUT_LATENCY: Message = Message::new("Input latency", "입력 레이턴시");
pub(crate) const ESTIMATED_INPUT_LATENCY: Message =
    Message::new("Estimated input latency", "추정 입력 레이턴시");
pub(crate) const OUTPUT_LATENCY: Message = Message::new("Output latency", "출력 레이턴시");
pub(crate) const ESTIMATED_OUTPUT_LATENCY: Message =
    Message::new("Estimated output latency", "추정 출력 레이턴시");
pub(crate) const STREAM_HEALTH: Message = Message::new("Stream status", "스트림 상태");

pub(crate) fn telemetry(
    locale: Locale,
    status: &EngineStatus,
) -> [(&'static str, Message, String); 5] {
    let actual = status.actual.as_ref().map_or_else(
        || UNCONNECTED.in_locale(locale).into(),
        |output| {
            let name = status.catalog.label(&output.choice.id);
            sentence!(
                locale,
                "{} · {} · {} channels",
                "{} · {} · {}채널",
                name.as_deref().unwrap_or(UNAVAILABLE.in_locale(locale)),
                rate(output.choice.rate_hz),
                output.channels
            )
        },
    );
    let (block_label, block) = if let Some(frames) = status.observed_block_frames {
        (MEASURED_BLOCK, Some(frames))
    } else if let Some(frames) = status.estimated_block_frames {
        (ESTIMATED_BLOCK, Some(frames))
    } else {
        (MEASURED_BLOCK, None)
    };
    let latency = |value: Option<std::time::Duration>| {
        value.map_or_else(
            || UNAVAILABLE.in_locale(locale).to_owned(),
            |value| format!("{:.1} ms", value.as_secs_f64() * 1000.),
        )
    };
    [
        ("active-output", ACTIVE_OUTPUT, actual),
        (
            "output-device-block",
            block_label,
            block.map_or_else(
                || UNAVAILABLE.in_locale(locale).to_owned(),
                |frames| buffer(locale, BufferChoice::Fixed(frames)),
            ),
        ),
        (
            "input-latency",
            if status.input_timing_estimated {
                ESTIMATED_INPUT_LATENCY
            } else {
                INPUT_LATENCY
            },
            latency(status.input_latency),
        ),
        (
            "output-latency",
            if status.output_timing_estimated {
                ESTIMATED_OUTPUT_LATENCY
            } else {
                OUTPUT_LATENCY
            },
            latency(status.estimated_latency),
        ),
        (
            "output-stream-status",
            STREAM_HEALTH,
            sentence!(
                locale,
                "{} dropouts · {} xruns",
                "끊김 {}회 · 버퍼 오류 {}회",
                status.dropouts,
                status.xruns
            ),
        ),
    ]
}

pub(crate) const REALTIME_DENIED: Message = Message::new(
    "The system did not grant real-time audio scheduling.",
    "시스템에서 실시간 오디오 스케줄링을 허용하지 않았습니다.",
);
pub(crate) const UNSUPPORTED_DEVICE: Message = Message::new(
    "No supported stereo configuration",
    "지원되는 스테레오 설정 없음",
);
pub(crate) const INVALID_DRAFT: Message = Message::new(
    "This output choice is no longer available. Select a device and try again.",
    "지원되는 장치, 샘플 레이트 및 버퍼 크기를 선택하세요.",
);
pub(crate) const ALREADY_OPEN: Message = Message::new(
    "An audio project is already open.",
    "오디오 프로젝트가 이미 열려 있습니다.",
);

pub(crate) fn non_finite(locale: Locale, count: u64) -> String {
    sentence!(
        locale,
        "{count} invalid output samples were silenced",
        "유효하지 않은 출력 샘플 {count}개를 음소거했습니다."
    )
}

pub(crate) fn audio_error(error: foil_audio::AudioError) -> super::Notice {
    use super::{Notice, recording, transport};
    use foil_audio::AudioError;
    match error {
        AudioError::Empty => transport::EMPTY_PLAY.into(),
        AudioError::ArrangementMonitoring => transport::ARRANGEMENT_MONITORING.into(),
        AudioError::PanicLatched => Message::new(
            "Output is muted. Resume output, then press Play.",
            "출력이 음소거되었습니다. 출력을 재개한 뒤 재생하세요.",
        )
        .into(),
        AudioError::RecordingBusy => recording::STOP_FIRST.into(),
        AudioError::RecordingResultPending => recording::BUSY.into(),
        AudioError::Input(_) | AudioError::InputStream(_) => {
            Notice::detail(recording::INPUT_ERROR, error)
        }
        AudioError::RecordingStorage(_) | AudioError::RecordingSnapshot(_) => {
            Notice::detail(recording::FINISH_ERROR, error)
        }
        _ => Notice::detail(FAULT, error),
    }
}
