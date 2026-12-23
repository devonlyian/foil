use std::time::Duration;

use super::{Locale, Message, catalog, sentence};

use foil_audio::{BufferChoice, EngineStatus, MonitoringMode, PlaybackState};

catalog! { "output":
    pub(crate) const OPEN = "Audio output…", "오디오 출력…";
    pub(crate) const TITLE = "Audio output", "오디오 출력";
    pub(crate) const DEVICE = "Playback device", "재생 장치";
    pub(crate) const RECORDING_DEVICE = "Recording device", "녹음 장치";
    pub(crate) const OPEN_RECORDING_SETUP = "Open recording setup…", "녹음 설정 열기…";
    const INPUT_UNCONNECTED = "No input connected", "연결된 입력 없음";
    pub(crate) const RATE = "Sample rate", "샘플 레이트";
    pub(crate) const BUFFER = "Device buffer size", "장치 버퍼 사이즈";
    pub(crate) const PROCESSING = "Processing", "프로세싱";
    pub(crate) const PROCESS_BLOCK = "Process block", "처리 블록";
    pub(crate) const MONITOR_MODE = "Monitoring", "모니터링";
    pub(crate) const STANDARD_MONITORING = "Standard monitoring", "표준 모니터링";
    pub(crate) const NATIVE_INSTRUMENTS = "Low-latency instruments", "악기 저지연 모니터링";
    pub(crate) const DIRECT_NEEDS_MONITOR =
        "Enable a track monitor before switching monitoring mode.",
        "모니터링 방식을 전환하려면 트랙 모니터를 먼저 켜세요.";
    pub(crate) const DIRECT_NEEDS_BLOCK =
        "Native Direct needs a process block larger than the device block.",
        "네이티브 직접 모니터링에는 장치 블록보다 큰 처리 블록이 필요합니다.";
    pub(crate) const HARDWARE_UNAVAILABLE = "Hardware Direct unavailable", "하드웨어 직접 모니터링 사용 불가";
    pub(crate) const EFFECTS = "Audio Unit processing", "Audio Unit 처리";
    pub(crate) const REFRESH = "Refresh", "새로 고침";
    pub(crate) const RETRY = "Retry", "다시 시도";
    pub(crate) const DETAILS = "Show details", "상세 보기";
    pub(crate) const HIDE_DETAILS = "Hide details", "상세 숨기기";
    pub(crate) const UNAVAILABLE = "Unavailable", "사용할 수 없음";
    pub(crate) const UNCONNECTED = "No output connected", "연결된 출력 없음";
    pub(crate) const SELECT_DEVICE = "Select a device", "장치 선택";
    pub(crate) const NO_DEVICES =
        "No audio outputs found. Connect an output and refresh the device list.",
        "지원되는 스테레오 출력이 없습니다. 장치를 연결하고 새로 고침을 누르세요.";
    pub(crate) const REFRESHING = "Refreshing audio outputs…", "오디오 출력 목록 갱신 중…";
    pub(crate) const APPLYING = "Applying audio output…", "오디오 출력 적용 중…";
    pub(crate) const APPLY_STOPS =
        "Changing the output stops playback. Press Play to start again.",
        "새 출력을 적용하면 재생이 멈춥니다. 적용 후 다시 재생하세요.";
    pub(crate) const FAULT = "Audio output needs attention", "오디오 출력을 확인하세요";
    pub(crate) const ACTIVE_OUTPUT = "Active output", "활성 출력";
    pub(crate) const MEASURED_BLOCK = "Measured block", "측정 블록";
    pub(crate) const ESTIMATED_BLOCK = "Estimated block", "추정 블록";
    pub(crate) const INPUT_LATENCY = "Input latency", "입력 레이턴시";
    pub(crate) const ESTIMATED_INPUT_LATENCY = "Estimated input latency", "추정 입력 레이턴시";
    pub(crate) const OUTPUT_LATENCY = "Output latency", "출력 레이턴시";
    pub(crate) const ESTIMATED_OUTPUT_LATENCY = "Estimated output latency", "추정 출력 레이턴시";
    pub(crate) const STREAM_HEALTH = "Stream status", "스트림 상태";
    pub(crate) const REALTIME_DENIED =
        "The system did not grant real-time audio scheduling.",
        "시스템에서 실시간 오디오 스케줄링을 허용하지 않았습니다.";
    pub(crate) const UNSUPPORTED_DEVICE = "No supported stereo configuration", "지원되는 스테레오 설정 없음";
    pub(crate) const INVALID_DRAFT =
        "This output choice is no longer available. Select a device and try again.",
        "지원되는 장치, 샘플 레이트 및 버퍼 크기를 선택하세요.";
    pub(crate) const ALREADY_OPEN = "An audio project is already open.", "오디오 프로젝트가 이미 열려 있습니다.";
    const MONITOR_STANDARD = "Standard", "표준";
    const MONITOR_NATIVE_DIRECT = "Native Direct", "네이티브 직접 모니터링";
    const MONITOR_HARDWARE_DIRECT = "Hardware Direct", "하드웨어 직접 모니터링";
    const EFFECT_DELAY = "Playback effect delay: {frames} frames", "재생 효과 지연: {frames}프레임";
    pub(crate) const EFFECT_DROPOUTS = "{count} dropouts", "끊김 {count}회";
    const STATE_STOPPED = "Stopped", "정지";
    const STATE_OPENING = "Opening output…", "출력 여는 중…";
    const STATE_BUFFERING = "Buffering…", "버퍼링 중…";
    const STATE_PLAYING = "Playing", "재생 중";
    const STATE_ENDED = "At project end", "프로젝트 끝";
    const BUFFER_DEFAULT = "Device default", "장치 기본값";
    const BUFFER_FRAMES = "{frames} frames", "{frames}프레임";
    const SUMMARY =
        "{state} · {device} · {rate} · {latency_label}: {latency} · {block} · {dropouts} dropouts",
        "{state} · {device} · {rate} · {latency_label}: {latency} · {block} · 끊김 {dropouts}회";
    const SELECTED_INPUT = "{name} · Selected", "{name} · 선택됨";
    const LATENCY_SAMPLES = "{ms} ms / {samples} samples", "{ms} ms / {samples} 샘플";
    const ACTIVE_FORMAT = "{name} · {rate} · {channels} channels", "{name} · {rate} · {channels}채널";
    const STREAM_COUNTS = "{dropouts} dropouts · {xruns} xruns", "끊김 {dropouts}회 · 버퍼 오류 {xruns}회";
    const NON_FINITE =
        "{count} invalid output samples were silenced",
        "유효하지 않은 출력 샘플 {count}개를 음소거했습니다.";
}

pub(crate) const MUTED: Message = Message::new("Output muted", "출력 음소거됨");
pub(crate) const RESUME: Message = Message::new("Resume output", "출력 재개");
pub(crate) const PANIC_LATCHED: Message = Message::new(
    "Output is muted. Resume output, then press Play.",
    "출력이 음소거되었습니다. 출력을 재개한 뒤 재생하세요.",
);

pub(crate) fn monitor_mode(locale: Locale, mode: MonitoringMode) -> &'static str {
    match mode {
        MonitoringMode::Standard => MONITOR_STANDARD,
        MonitoringMode::NativeDirect => MONITOR_NATIVE_DIRECT,
        MonitoringMode::HardwareDirect => MONITOR_HARDWARE_DIRECT,
    }
    .in_locale(locale)
}

pub(crate) fn effect_delay(locale: Locale, frames: u64) -> String {
    sentence!(locale, EFFECT_DELAY, frames)
}

pub(crate) fn state(locale: Locale, state: PlaybackState) -> &'static str {
    match state {
        PlaybackState::Stopped => STATE_STOPPED,
        PlaybackState::Opening => STATE_OPENING,
        PlaybackState::Buffering => STATE_BUFFERING,
        PlaybackState::Playing => STATE_PLAYING,
        PlaybackState::Ended => STATE_ENDED,
        PlaybackState::Fault => FAULT,
    }
    .in_locale(locale)
}

pub(crate) fn rate(hz: u32) -> String {
    format!("{} kHz", f64::from(hz) / 1000.)
}

pub(crate) fn buffer(locale: Locale, choice: BufferChoice) -> String {
    match choice {
        BufferChoice::Default => BUFFER_DEFAULT.in_locale(locale).into(),
        BufferChoice::Fixed(frames) => sentence!(locale, BUFFER_FRAMES, frames),
    }
}

pub(crate) fn summary_warning(status: &EngineStatus, has_error: bool) -> Option<Message> {
    if status.panic_latched {
        Some(MUTED)
    } else if has_error || status.state == PlaybackState::Fault {
        Some(FAULT)
    } else {
        None
    }
}

pub(crate) fn summary(locale: Locale, status: &EngineStatus, has_error: bool) -> String {
    if let Some(message) = summary_warning(status, has_error) {
        return message.in_locale(locale).into();
    }
    let Some(actual) = &status.actual else {
        return UNCONNECTED.in_locale(locale).into();
    };
    let state = state(locale, status.state);
    let device = status.catalog.label(&actual.choice.id);
    let block = status.observed_block_frames.map_or_else(
        || UNAVAILABLE.in_locale(locale).to_owned(),
        |frames| sentence!(locale, BUFFER_FRAMES, frames),
    );
    let latency_label = output_latency_label(status).in_locale(locale);
    let latency = latency(
        locale,
        status.estimated_latency,
        Some(actual.choice.rate_hz),
    );
    sentence!(
        locale,
        SUMMARY,
        state,
        device = device.as_deref().unwrap_or(UNAVAILABLE.in_locale(locale)),
        rate = rate(actual.choice.rate_hz),
        latency_label,
        latency,
        block,
        dropouts = status.dropouts
    )
}

fn output_latency_label(status: &EngineStatus) -> Message {
    if status.output_timing_estimated {
        ESTIMATED_OUTPUT_LATENCY
    } else {
        OUTPUT_LATENCY
    }
}

pub(crate) fn recording_device(locale: Locale, status: &EngineStatus) -> String {
    if let Some(actual) = &status.actual_input {
        return status
            .input_catalog
            .label(actual.choice().id())
            .unwrap_or_else(|| UNAVAILABLE.in_locale(locale).into());
    }
    let Some(selected) = &status.selected_input else {
        return INPUT_UNCONNECTED.in_locale(locale).into();
    };
    let Some(name) = status.input_catalog.label(selected.id()) else {
        return UNAVAILABLE.in_locale(locale).into();
    };
    sentence!(locale, SELECTED_INPUT, name)
}

pub(crate) fn latency(locale: Locale, duration: Option<Duration>, rate_hz: Option<u32>) -> String {
    let Some(duration) = duration else {
        return UNAVAILABLE.in_locale(locale).into();
    };
    let seconds = duration.as_secs_f64();
    let ms = seconds * 1000.;
    if let Some(rate_hz) = rate_hz {
        let samples = (seconds * f64::from(rate_hz)).round() as u64;
        sentence!(
            locale,
            LATENCY_SAMPLES,
            ms = format_args!("{ms:.1}"),
            samples
        )
    } else {
        format!("{ms:.1} ms")
    }
}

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
                ACTIVE_FORMAT,
                name = name.as_deref().unwrap_or(UNAVAILABLE.in_locale(locale)),
                rate = rate(output.choice.rate_hz),
                channels = output.channels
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
            latency(
                locale,
                status.input_latency,
                status.actual_input.as_ref().map(|input| input.rate_hz()),
            ),
        ),
        (
            "output-latency",
            output_latency_label(status),
            latency(
                locale,
                status.estimated_latency,
                status.actual.as_ref().map(|output| output.choice.rate_hz),
            ),
        ),
        (
            "output-stream-status",
            STREAM_HEALTH,
            sentence!(
                locale,
                STREAM_COUNTS,
                dropouts = status.dropouts,
                xruns = status.xruns
            ),
        ),
    ]
}

pub(crate) fn non_finite(locale: Locale, count: u64) -> String {
    sentence!(locale, NON_FINITE, count)
}

pub(crate) fn audio_error(error: foil_audio::AudioError) -> super::Notice {
    use super::{Notice, recording, transport};
    use foil_audio::AudioError;
    match error {
        AudioError::Empty => transport::EMPTY_PLAY.into(),
        AudioError::ArrangementMonitoring => transport::ARRANGEMENT_MONITORING.into(),
        AudioError::PanicLatched => PANIC_LATCHED.into(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use foil_audio::{AudioEngine, InputChoice, resolve_input, resolve_output};

    #[test]
    fn telemetry_uses_each_actual_stream_rate_and_unrounded_duration() {
        let (mut engine, _output) = AudioEngine::with_manual_output(48_000).unwrap();
        let mut status = engine.poll();
        let choice = status.selected.clone().unwrap();
        status.actual = Some(resolve_output(&status.catalog, &choice).unwrap());
        let selected = InputChoice::new(choice.id.clone(), 2, BufferChoice::Default);
        status.selected = Some(foil_audio::OutputChoice {
            rate_hz: 44_100,
            ..choice
        });
        status.actual_input = Some(resolve_input(&status.catalog, &selected, 44_100).unwrap());
        status.input_latency = Some(Duration::from_millis(10));
        status.estimated_latency = Some(Duration::from_millis(10));
        status.input_timing_estimated = true;

        let [_, _, (_, input_label, input), (_, output_label, output), _] =
            telemetry(Locale::Ko, &status);
        assert_eq!(input_label, ESTIMATED_INPUT_LATENCY);
        assert_eq!(input, "10.0 ms / 441 샘플");
        assert_eq!(output_label, OUTPUT_LATENCY);
        assert_eq!(output, "10.0 ms / 480 샘플");

        status.actual_input = None;
        status.selected_input = Some(selected);
        status.estimated_latency = Some(Duration::from_micros(10_049));
        status.output_timing_estimated = true;
        let [_, _, (_, _, input), (_, _, output), _] = telemetry(Locale::En, &status);
        assert_eq!(input, "10.0 ms");
        assert_eq!(output, "10.0 ms / 482 samples");
        let text = summary(Locale::En, &status, false);
        assert!(text.contains("Estimated output latency: 10.0 ms / 482 samples"));

        status.panic_latched = true;
        assert_eq!(summary(Locale::En, &status, true), "Output muted");
        status.panic_latched = false;
        assert_eq!(
            summary(Locale::En, &status, true),
            "Audio output needs attention"
        );
        status.actual = None;
        assert_eq!(summary(Locale::En, &status, false), "No output connected");
        status.estimated_latency = None;
        assert_eq!(telemetry(Locale::En, &status)[3].2, "Unavailable");
    }

    #[test]
    fn recording_readout_prefers_the_actual_device_and_explains_selection() {
        let (mut engine, _output) = AudioEngine::with_manual_output(48_000).unwrap();
        let mut status = engine.poll();
        assert_eq!(recording_device(Locale::En, &status), "No input connected");

        status.input_catalog = status.catalog.clone();
        let first = &status.catalog.devices[0].id;
        let second = &status.catalog.devices[1].id;
        status.selected_input = Some(InputChoice::new(first.clone(), 2, BufferChoice::Default));
        assert_eq!(
            recording_device(Locale::Ko, &status),
            "Manual output (1, 2 ch) · 선택됨"
        );
        let actual = InputChoice::new(second.clone(), 2, BufferChoice::Default);
        status.actual_input = Some(resolve_input(&status.input_catalog, &actual, 48_000).unwrap());
        assert_eq!(
            recording_device(Locale::En, &status),
            "Manual output (2, 2 ch)"
        );

        status.input_catalog = Default::default();
        assert_eq!(recording_device(Locale::En, &status), "Unavailable");
    }
}
