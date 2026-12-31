//! Live's own audio devices: the output and input choice, the microphone permission and feedback
//! consent, the mic pre-gain and what the engine reports about the connected devices.
//!
//! Choices live in application memory only. Nothing here opens a stream or asks for microphone
//! access until the user turns the mic on.

mod soundcheck;

use std::time::Duration;

use foil_audio::{
    BufferChoice, DeviceCatalog, DeviceId, InputAccess, InputAccessError, InputChoice, InputRoute,
    OutputChoice, resolve_input, resolve_output,
};
use gpui_kit::component::{
    ActiveTheme as _,
    slider::{Slider, SliderEvent, SliderState},
};

use super::selection::OUTPUT_LOST;
use super::transport::LiveTransportAction;
use super::*;
use crate::{
    arrange::{button, column, row},
    messages::{Locale, Message, output as output_copy},
    output::choice_row,
    preferences::{settings_group, settings_readout},
    theme::{self, palette},
};

const TITLE: Message = Message::new("Audio devices", "오디오 장치");
const STATS: Message = Message::new("Performance", "성능");
const CLOSE: Message = Message::new("Close", "닫기");
const REFRESH: Message = Message::new("Refresh devices", "장치 새로고침");
const NOT_CONNECTED: Message = Message::new("Output not connected", "출력 연결 안 됨");
const OUTPUT: Message = Message::new("Output", "출력");
const INPUT: Message = Message::new("Microphone", "마이크");
const RATE: Message = Message::new("Sample rate", "샘플레이트");
const BUFFER: Message = Message::new("Buffer", "버퍼");
const CHANNEL: Message = Message::new("Channel", "채널");
const SELECT_DEVICE: Message = Message::new("Select a device", "장치를 선택하세요");
const SELECT_CHANNEL: Message = Message::new("Select a channel", "채널을 선택하세요");
const STEREO: Message = Message::new("Stereo", "스테레오");
const MONO: Message = Message::new("Mono", "모노");
const OUTPUT_UNUSABLE: Message = Message::new(
    "The output cannot run at a fixed buffer of 32 to 256 frames. Connect or select another output.",
    "이 출력은 32~256프레임 고정 버퍼로 동작할 수 없습니다. 다른 출력을 연결하거나 선택하세요.",
);
const LOCKED: Message = Message::new(
    "Stop the backing track and turn the mic off to change devices.",
    "장치를 바꾸려면 반주를 정지하고 마이크를 끄세요.",
);
const MIC_GAIN: Message = Message::new("Mic pre-gain", "마이크 입력 게인");
const GAIN_DOWN: Message = Message::new("Lower mic pre-gain by 1 dB", "마이크 입력 게인 1 dB 낮춤");
const GAIN_UP: Message = Message::new("Raise mic pre-gain by 1 dB", "마이크 입력 게인 1 dB 올림");
const GAIN_RESET: Message = Message::new("Reset to 0 dB", "0 dB로 초기화");

const MIC_ON: Message = Message::new("Mic on", "마이크 켜짐");
const MIC_OFF: Message = Message::new("Mic off", "마이크 꺼짐");
const MIC_MUTED: Message = Message::new("Mic muted", "마이크 음소거됨");
const MIC_WAITING: Message = Message::new("Waiting for permission", "권한 확인 중");
const MIC_STARTING: Message = Message::new("Turning mic on…", "마이크 켜는 중…");
const TURN_ON: Message = Message::new("Turn mic on…", "마이크 켜기…");
const TURN_OFF: Message = Message::new("Turn mic off", "마이크 끄기");
const CONSENT_TITLE: Message = Message::new("Turn the microphone on?", "마이크를 켤까요?");
const CONSENT_FEEDBACK: Message = Message::new(
    "Your voice plays through the output immediately. Use headphones; open speakers can cause loud feedback.",
    "목소리가 출력으로 바로 재생됩니다. 헤드폰을 사용하세요. 스피커를 쓰면 큰 하울링이 생길 수 있습니다.",
);
const CONSENT_DEVICE: Message = Message::new("Input", "입력");
const CONSENT_CANCEL: Message = Message::new("Cancel", "취소");
const CONSENT_CONFIRM: Message =
    Message::new("Headphones ready, turn mic on", "헤드폰 확인, 마이크 켜기");
const NEEDS_INPUT: Message = Message::new(
    "Select a microphone, channel and working output before turning the mic on.",
    "마이크를 켜기 전에 마이크, 채널과 동작하는 출력을 선택하세요.",
);
const PANIC_LATCHED: Message = Message::new(
    "Output is muted by Panic. Resume output before turning the mic on.",
    "긴급 음소거 중입니다. 마이크를 켜기 전에 출력을 재개하세요.",
);
const PERMISSION_GRANTED: Message = Message::new(
    "Microphone access allowed. Press Mic again to turn it on.",
    "마이크 권한이 허용되었습니다. 켜려면 마이크를 다시 누르세요.",
);
const PERMISSION_DENIED: Message = Message::new(
    "Microphone access is denied. Allow Foil in the system privacy settings, then try again.",
    "마이크 권한이 거부되었습니다. 시스템 개인정보 보호 설정에서 Foil을 허용한 뒤 다시 시도하세요.",
);
const PERMISSION_FAILED: Message = Message::new(
    "Microphone access could not be checked. Try again.",
    "마이크 권한을 확인하지 못했습니다. 다시 시도하세요.",
);
const REQUEST_STALE: Message = Message::new(
    "The setup changed while waiting for permission. The mic stayed off.",
    "권한을 기다리는 동안 설정이 바뀌어 마이크를 켜지 않았습니다.",
);

const ACTUAL_OUTPUT: Message = Message::new("Connected output", "연결된 출력");
const ACTUAL_INPUT: Message = Message::new("Connected input", "연결된 입력");
const PROCESSING: Message = Message::new("Processing latency", "처리 지연");
const ROUND_TRIP: Message = Message::new("Mic → output", "마이크 → 출력");
const DRIVER_TIMES: Message = Message::new("Device I/O (in / out)", "장치 지연 (입력 / 출력)");
const TIMING_NOTE: Message = Message::new(
    "Mic → output uses device timestamps, monitor buffering and processing delay. Not an analog loopback test.",
    "마이크 → 출력은 장치 시각, 모니터 버퍼와 처리 지연을 반영합니다. 아날로그 루프백 측정값은 아닙니다.",
);
const AUDIO_LOAD: Message = Message::new("DSP load (now / peak)", "DSP 부하 (현재 / 최대)");
const LOAD_NOTE: Message = Message::new(
    "DSP load is output rendering time, not total CPU use. Over 100% means a missed deadline. External plug-ins run separately.",
    "DSP 부하는 전체 CPU 사용률이 아니라 출력 처리에 쓴 시간 비율입니다. 100%를 넘으면 마감을 놓친 것입니다. 외부 플러그인은 별도로 실행됩니다.",
);
const HOST_TIME: Message = Message::new(
    "Slowest plug-in reply (recent / peak / deadline)",
    "가장 느린 플러그인 응답 (최근 / 최대 / 마감)",
);
const HOST_BUSY: Message = Message::new(
    "Plug-in response reached 75% of its time limit. Consider fewer effects before dropouts occur.",
    "플러그인 응답 시간이 한도의 75%에 도달했습니다. 끊김이 생기기 전에 이펙트 수를 줄여 보세요.",
);
const DEADLINES: Message = Message::new("Missed deadlines", "처리 시간 초과");
const BLOCK_CHANGES: Message = Message::new("Unexpected output blocks", "출력 블록 크기 불일치");
const DROPPED_INPUT: Message = Message::new("Input frames skipped", "건너뛴 입력 프레임");
const MONITOR_GAPS: Message = Message::new("Monitor / plug-in gaps", "끊김 (모니터 / 플러그인)");
const UNMEASURED: Message = Message::new("Not measured", "미측정");
const OVER_PROCESSING: Message = Message::new("over the 30 ms budget", "30 ms 예산 초과");
const OVER_ROUND_TRIP: Message = Message::new("over the 50 ms target", "50 ms 목표 초과");
const DROPOUTS: Message = Message::new(
    "Dropouts (backing / output / input)",
    "끊김 (반주 / 출력 / 입력)",
);
const NON_FINITE: Message = Message::new("Invalid samples blocked", "차단한 잘못된 샘플");
const NOT_OPEN: Message = Message::new("Not open", "열리지 않음");
const OUTPUT_FAULT: Message = Message::new("Output problem", "출력 문제");
const INPUT_FAULT: Message = Message::new("Microphone problem", "마이크 문제");

const GAIN_MIN_DB: f32 = -24.;
const GAIN_MAX_DB: f32 = 12.;
/// Fixed buffers in the order Live prefers them.
const BUFFERS: [u32; 4] = [128, 256, 64, 32];

#[cfg(test)]
pub(crate) type AccessSource =
    Box<dyn Fn() -> async_channel::Receiver<Result<InputAccess, InputAccessError>>>;

/// What a microphone request was made against; a later mismatch drops it.
#[derive(Clone, Copy, Eq, PartialEq)]
struct MicScope {
    serial: u64,
    document: u64,
    devices: u64,
}

struct GainSlider {
    state: Entity<SliderState>,
    _subscription: Subscription,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum DevicePage {
    #[default]
    Setup,
    Check,
    Performance,
}

#[derive(Default)]
pub(crate) struct Devices {
    page: DevicePage,
    pub(crate) visible: bool,
    /// Advances on every device or channel change.
    pub(crate) generation: u64,
    pub(crate) mic_gain_db: f32,
    /// `None` follows the output selected for the arrangement.
    output: Option<OutputChoice>,
    /// The output went away while open. No output is used until one is picked again.
    output_lost: bool,
    input: Option<InputChoice>,
    route: Option<InputRoute>,
    consent: Option<MicScope>,
    consent_focus: Option<FocusHandle>,
    request: Option<(MicScope, Task<()>)>,
    serial: u64,
    restore: Option<FocusHandle>,
    gain_slider: Option<GainSlider>,
    #[cfg(test)]
    pub(crate) access: Option<AccessSource>,
}

/// Live always asks for a fixed block, so the plugin latency it sums is the block it gets.
fn with_fixed_buffer(catalog: &DeviceCatalog, mut choice: OutputChoice) -> Option<OutputChoice> {
    if !matches!(choice.buffer, BufferChoice::Fixed(_)) {
        let record = catalog
            .devices
            .iter()
            .find(|record| record.id == choice.id)?;
        choice.buffer = BUFFERS
            .into_iter()
            .map(BufferChoice::Fixed)
            .find(|&buffer| {
                record
                    .buffers(choice.rate_hz)
                    .any(|offered| offered == buffer)
            })?;
    }
    resolve_output(catalog, &choice).ok()?;
    Some(choice)
}

/// The largest channel count of `id` that resolves at `rate_hz`, at a buffer matching `frames`
/// when the input offers it.
fn input_choice(
    catalog: &DeviceCatalog,
    id: &DeviceId,
    rate_hz: u32,
    frames: BufferChoice,
) -> Option<InputChoice> {
    let record = catalog.devices.iter().find(|record| &record.id == id)?;
    let channels = record
        .configs
        .iter()
        .map(|config| config.channels)
        .filter(|&channels| {
            let choice = InputChoice::new(id.clone(), channels, BufferChoice::Default);
            resolve_input(catalog, &choice, rate_hz).is_ok()
        })
        .max()?;
    let matching = InputChoice::new(id.clone(), channels, frames);
    Some(if resolve_input(catalog, &matching, rate_hz).is_ok() {
        matching
    } else {
        InputChoice::new(id.clone(), channels, BufferChoice::Default)
    })
}

fn route_label(locale: Locale, route: InputRoute) -> String {
    match route {
        InputRoute::Mono(first) => format!("{} {}", MONO.in_locale(locale), first + 1),
        InputRoute::Stereo(first, second) => {
            format!("{} {}–{}", STEREO.in_locale(locale), first + 1, second + 1)
        }
    }
}

fn milliseconds(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1000.)
}

impl FoilApp {
    /// What the engine reports for the streams it still holds open.
    fn live_open_streams(&self) -> Option<&LiveStatus> {
        self.live
            .port
            .as_ref()
            .filter(|port| port.is_alive())
            .and(self.live.status.as_ref())
    }

    /// The output Live opens: the explicit choice, or the arrangement's selected output, with a
    /// fixed buffer. A missing device is never replaced by the system default, and a lost output
    /// is not used again until the user picks it. While the selected output is open it stays
    /// usable, whatever a later device list says.
    pub(crate) fn live_output_choice(&self) -> Option<OutputChoice> {
        if self.live_needs_output() {
            return None;
        }
        let status = &self.audio.as_ref()?.status;
        let choice = self
            .live
            .devices
            .output
            .clone()
            .or_else(|| status.selected.clone())?;
        let open = self
            .live_open_streams()
            .and_then(|live| live.output.as_ref())
            .map(|output| &output.choice)
            .filter(|open| {
                open.id == choice.id
                    && open.rate_hz == choice.rate_hz
                    && (choice.buffer == BufferChoice::Default || choice.buffer == open.buffer)
            });
        match open {
            Some(open) => Some(open.clone()),
            None => with_fixed_buffer(&status.catalog, choice),
        }
    }

    /// The microphone and channels the user picked, if they still resolve against the output.
    pub(crate) fn live_input(&self) -> Option<(InputChoice, InputRoute)> {
        let choice = self.live.devices.input.clone()?;
        let route = self.live.devices.route?;
        let rate_hz = self.live_output_choice()?.rate_hz;
        let open = self
            .live_open_streams()
            .and_then(|live| live.input.as_ref())
            .is_some_and(|input| input.choice() == &choice && input.rate_hz() == rate_hz);
        if !open {
            let catalog = &self.audio.as_ref()?.status.input_catalog;
            resolve_input(catalog, &choice, rate_hz).ok()?;
        }
        let last = match route {
            InputRoute::Mono(first) => first,
            InputRoute::Stereo(_, second) => second,
        };
        (last < choice.channels()).then_some((choice, route))
    }

    /// Drops a request still waiting on the lost output and requires a new pick, even if the
    /// same device comes back.
    pub(crate) fn live_output_lost(&mut self, cx: &mut Context<Self>) {
        self.live_devices_cancel(cx);
        self.live.devices.output_lost = true;
        cx.notify();
    }

    pub(crate) fn live_needs_output(&self) -> bool {
        self.live.devices.output_lost
    }

    pub(crate) fn live_mic_on(&self) -> bool {
        self.live.mic_on()
    }

    pub(crate) fn live_mic_text(&self, cx: &App) -> &'static str {
        let confirmed = self.live.status.as_ref().filter(|status| status.mic_on);
        if let Some(status) = confirmed {
            if status.mic_muted { MIC_MUTED } else { MIC_ON }
        } else if self.live_mic_on() {
            MIC_STARTING
        } else if self.live.devices.request.is_some() {
            MIC_WAITING
        } else {
            MIC_OFF
        }
        .text(cx)
    }

    /// What the engine confirmed about the output, for the toolbar.
    pub(crate) fn live_devices_toolbar_text(&self, cx: &App) -> String {
        let connected = self
            .live
            .status
            .as_ref()
            .and_then(|status| status.output.as_ref())
            .zip(self.audio.as_ref())
            .map(|(output, audio)| {
                let id = &output.choice.id;
                let name = audio
                    .status
                    .catalog
                    .label(id)
                    .unwrap_or_else(|| id.to_string());
                format!("{name} · {} Hz", output.choice.rate_hz)
            });
        connected.unwrap_or_else(|| NOT_CONNECTED.text(cx).to_owned())
    }

    pub(crate) fn live_toggle_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.devices.visible {
            self.close_live_devices(window, cx);
        } else {
            self.open_live_devices(window, cx);
        }
    }

    /// Mic off applies at once. Mic on first asks for consent, then for system access.
    pub(crate) fn live_request_mic(
        &mut self,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !on {
            self.live_devices_cancel(cx);
            self.live_transport(LiveTransportAction::SetMic(false), window, cx);
            return;
        }
        if self.live.document.is_none()
            || self.live_mic_on()
            || self.live.devices.consent.is_some()
            || self.live.devices.request.is_some()
        {
            return;
        }
        if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.status.panic_latched)
        {
            self.live_notice(PANIC_LATCHED.text(cx), cx);
            return;
        }
        self.open_live_devices(window, cx);
        if self.live_input().is_none() {
            self.live_notice(NEEDS_INPUT.text(cx), cx);
            return;
        }
        let scope = self.live_mic_scope();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.live.devices.consent = Some(scope);
        self.live.devices.consent_focus = Some(focus);
        cx.notify();
    }

    /// Drops a pending consent or permission request, for Panic, closing and leaving Live.
    pub(crate) fn live_devices_cancel(&mut self, cx: &mut Context<Self>) {
        let devices = &mut self.live.devices;
        let consent = devices.consent.take().is_some();
        devices.consent_focus = None;
        if devices.request.take().is_some() || consent {
            cx.notify();
        }
    }

    /// Closes the consent first, then the panel. Returns whether Escape was used.
    pub(crate) fn live_devices_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.live.devices.consent.is_some() {
            self.cancel_live_consent(window, cx);
        } else if self.live.devices.visible {
            self.close_live_devices(window, cx);
        } else {
            return false;
        }
        true
    }

    fn live_mic_scope(&mut self) -> MicScope {
        self.live.devices.serial += 1;
        MicScope {
            serial: self.live.devices.serial,
            document: self.live.generation,
            devices: self.live.devices.generation,
        }
    }

    fn open_live_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live.devices.page = DevicePage::Setup;
        if self.live.devices.gain_slider.is_none() {
            let value = self.live.devices.mic_gain_db;
            let state = cx.new(|_| {
                SliderState::new()
                    .min(GAIN_MIN_DB)
                    .max(GAIN_MAX_DB)
                    .step(1.)
                    .default_value(value)
            });
            let subscription = cx.subscribe(&state, |app, _, event: &SliderEvent, cx| {
                if let SliderEvent::Change(value) = event {
                    app.apply_live_mic_gain(value.end(), cx);
                }
            });
            self.live.devices.gain_slider = Some(GainSlider {
                state,
                _subscription: subscription,
            });
        }
        if !self.live.devices.visible {
            self.live.devices.visible = true;
            self.live.devices.restore = window.focused(cx);
            self.refresh_live_devices(cx);
        }
    }

    fn close_live_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live_devices_cancel(cx);
        self.live.devices.visible = false;
        match self.live.devices.restore.take() {
            Some(focus) => focus.focus(window, cx),
            None => self.live.focus.focus(window, cx),
        }
        cx.notify();
    }

    fn refresh_live_devices(&mut self, cx: &mut Context<Self>) {
        if let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) {
            engine.refresh_outputs();
            engine.refresh_inputs();
        }
        self.ensure_audio_clock(cx);
        cx.notify();
    }

    fn cancel_live_consent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live.devices.consent = None;
        self.live.devices.consent_focus = None;
        self.live.focus.focus(window, cx);
        cx.notify();
    }

    fn confirm_live_mic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scope) = self.live.devices.consent.take() else {
            return;
        };
        self.live.devices.consent_focus = None;
        self.live.focus.focus(window, cx);
        let access = self.request_live_access();
        let task = cx.spawn_in(window, async move |app, cx| {
            let result = access.recv().await;
            app.update_in(cx, |app, window, cx| {
                app.finish_live_access(scope, result, window, cx)
            })
            .ok();
        });
        self.live.devices.request = Some((scope, task));
        cx.notify();
    }

    fn request_live_access(
        &self,
    ) -> async_channel::Receiver<Result<InputAccess, InputAccessError>> {
        #[cfg(not(test))]
        return foil_audio::request_input_access();
        #[cfg(test)]
        {
            if let Some(access) = &self.live.devices.access {
                return access();
            }
            let (send, receive) = async_channel::bounded(1);
            send.try_send(Err(InputAccessError::Denied))
                .expect("permission test channel is open");
            receive
        }
    }

    fn finish_live_access(
        &mut self,
        scope: MicScope,
        result: Result<Result<InputAccess, InputAccessError>, async_channel::RecvError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .live
            .devices
            .request
            .as_ref()
            .is_none_or(|(pending, _)| *pending != scope)
        {
            return;
        }
        // This runs inside the task being dropped; it has no further await.
        self.live.devices.request = None;
        let stale = !self.live.visible
            || scope.document != self.live.generation
            || scope.devices != self.live.devices.generation
            || self.live_input().is_none()
            || self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.status.panic_latched);
        match result {
            Ok(Ok(InputAccess::Ready)) if stale => self.live_notice(REQUEST_STALE.text(cx), cx),
            Ok(Ok(InputAccess::Ready)) => {
                self.live_transport(LiveTransportAction::SetMic(true), window, cx)
            }
            Ok(Ok(InputAccess::PromptGranted)) => self.live_notice(PERMISSION_GRANTED.text(cx), cx),
            Ok(Err(InputAccessError::Denied)) => self.live_notice(PERMISSION_DENIED.text(cx), cx),
            Ok(Err(error)) => self.live_notice(error, cx),
            Err(_) => self.live_notice(PERMISSION_FAILED.text(cx), cx),
        }
        cx.notify();
    }

    fn live_devices_locked(&self) -> bool {
        self.live.playing()
            || self.live.applying_edit()
            || self.live_mic_on()
            || self.live.devices.request.is_some()
    }

    /// Records a device change and lets playback drop what was prepared for the old one.
    fn live_devices_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live.devices.generation += 1;
        self.live.devices.consent = None;
        self.live.devices.consent_focus = None;
        self.live_devices_changed(window, cx);
        cx.notify();
    }

    fn set_live_output(
        &mut self,
        choice: OutputChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live_devices_locked() || self.live_output_choice().as_ref() == Some(&choice) {
            return;
        }
        self.live.devices.output = Some(choice);
        self.live.devices.output_lost = false;
        self.live_devices_edited(window, cx);
    }

    fn set_live_input(&mut self, choice: InputChoice, window: &mut Window, cx: &mut Context<Self>) {
        if self.live_devices_locked() || self.live.devices.input.as_ref() == Some(&choice) {
            return;
        }
        let devices = &mut self.live.devices;
        // Channel numbers belong to a device; another device needs a new explicit choice.
        if devices.input.as_ref().map(InputChoice::id) != Some(choice.id()) {
            devices.route = None;
        }
        devices.input = Some(choice);
        self.live_devices_edited(window, cx);
    }

    fn set_live_route(&mut self, route: InputRoute, window: &mut Window, cx: &mut Context<Self>) {
        if self.live_devices_locked() || self.live.devices.route == Some(route) {
            return;
        }
        self.live.devices.route = Some(route);
        self.live_devices_edited(window, cx);
    }

    fn apply_live_mic_gain(&mut self, db: f32, cx: &mut Context<Self>) {
        let db = db.clamp(GAIN_MIN_DB, GAIN_MAX_DB);
        self.live.devices.mic_gain_db = db;
        self.live_mic_gain_changed(cx);
        cx.notify();
    }

    fn step_live_mic_gain(&mut self, db: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_live_mic_gain(db, cx);
        let db = self.live.devices.mic_gain_db;
        if let Some(slider) = &self.live.devices.gain_slider {
            slider
                .state
                .update(cx, |state, cx| state.set_value(db, window, cx));
        }
    }

    pub(crate) fn render_live_devices(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // A refreshed catalog can drop the input or output a consent names. The consent would
        // then have nothing to show but still lock the tabs and ignore the Mic button.
        if self.live.devices.consent.is_some() && self.live_input().is_none() {
            self.live_devices_cancel(cx);
            self.live_notice(NEEDS_INPUT.text(cx), cx);
        }
        let p = palette(cx);
        let locked = self.live_devices_locked();
        let page = self.live.devices.page;
        let tabs = [
            ("live-device-setup", DevicePage::Setup, TITLE),
            ("live-device-check", DevicePage::Check, soundcheck::TITLE),
            ("live-device-performance", DevicePage::Performance, STATS),
        ];
        let header = row()
            .flex_none()
            .gap_2()
            .flex_wrap()
            .children(tabs.map(|(id, target, label)| {
                live_button(
                    id,
                    label.text(cx),
                    page == target,
                    self.live.devices.consent.is_none(),
                    move |app, _, cx| {
                        app.live.devices.page = target;
                        cx.notify();
                    },
                    cx,
                )
            }))
            .child(div().flex_1())
            .child(
                button("live-devices-refresh", REFRESH.text(cx))
                    .outline()
                    .tab_stop(true)
                    .on_click(cx.listener(|app, _, _, cx| app.refresh_live_devices(cx))),
            )
            .child(
                button("live-devices-close", CLOSE.text(cx))
                    .tab_stop(true)
                    .on_click(cx.listener(|app, _, window, cx| app.close_live_devices(window, cx))),
            );
        let content = match page {
            DevicePage::Setup => column()
                .gap_3()
                .child(self.render_live_consent(window, cx))
                .when(locked, |panel| {
                    panel.child(div().text_color(p.secondary).child(LOCKED.text(cx)))
                })
                .child(self.render_live_output(locked, cx))
                .child(self.render_live_microphone(locked, cx)),
            DevicePage::Check => self.render_soundcheck(cx),
            DevicePage::Performance => self.render_live_telemetry(cx),
        };
        column()
            .id("live-devices-panel")
            .size_full()
            .min_h_0()
            .gap_3()
            .p_3()
            .text_size(theme::BODY_SIZE)
            .child(header)
            .child(
                column()
                    .id(match page {
                        DevicePage::Setup if self.live.devices.consent.is_some() => {
                            "live-consent-scroll"
                        }
                        DevicePage::Setup => "live-setup-scroll",
                        DevicePage::Check => "live-check-scroll",
                        DevicePage::Performance => "live-performance-scroll",
                    })
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content.flex_none()),
            )
            .into_any_element()
    }

    fn render_live_consent(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (Some(_), Some(focus), Some((input, route))) = (
            self.live.devices.consent,
            self.live.devices.consent_focus.clone(),
            self.live_input(),
        ) else {
            return div();
        };
        let locale = Locale::get(cx);
        let name = self
            .audio
            .as_ref()
            .and_then(|audio| audio.status.input_catalog.label(input.id()))
            .unwrap_or_else(|| input.id().to_string());
        let device = format!(
            "{}: {name} · {}",
            CONSENT_DEVICE.text(cx),
            route_label(locale, route)
        );
        let p = palette(cx);
        let cancel_focused = focus.is_focused(window);
        // The group holds focus when it opens, so Enter cancels unless a button was chosen.
        let body = column()
            .id("live-mic-consent")
            .role(Role::Group)
            .test_support()
            .track_focus(&focus)
            .aria_label(CONSENT_TITLE.text(cx))
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter"
                    && app
                        .live
                        .devices
                        .consent_focus
                        .as_ref()
                        .is_some_and(|focus| focus.is_focused(window))
                {
                    cx.stop_propagation();
                    app.cancel_live_consent(window, cx);
                }
            }))
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(p.warn)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(CONSENT_TITLE.text(cx)),
            )
            .child(div().whitespace_normal().child(device))
            .child(div().whitespace_normal().child(CONSENT_FEEDBACK.text(cx)))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        button("live-mic-cancel", CONSENT_CANCEL.text(cx))
                            .outline()
                            .tab_stop(true)
                            .when(cancel_focused, |button| button.border_color(p.accent))
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.cancel_live_consent(window, cx)
                            })),
                    )
                    .child(
                        button("live-mic-confirm", CONSENT_CONFIRM.text(cx))
                            .tab_stop(true)
                            .on_click(
                                cx.listener(|app, _, window, cx| app.confirm_live_mic(window, cx)),
                            ),
                    ),
            );
        div().child(body)
    }

    fn render_live_output(&self, locked: bool, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let Some(audio) = &self.audio else {
            return div();
        };
        let locale = Locale::get(cx);
        let catalog = &audio.status.catalog;
        let shown = self
            .live
            .devices
            .output
            .as_ref()
            .or(audio.status.selected.as_ref())
            .filter(|_| !self.live_needs_output());
        let record =
            shown.and_then(|choice| catalog.devices.iter().find(|record| record.id == choice.id));
        let devices = catalog
            .devices
            .iter()
            .filter_map(|record| {
                let label = catalog.label(&record.id)?;
                let selected = shown.is_some_and(|choice| choice.id == record.id);
                let choice = record.rates_hz().find_map(|rate_hz| {
                    with_fixed_buffer(
                        catalog,
                        OutputChoice {
                            id: record.id.clone(),
                            rate_hz,
                            buffer: BufferChoice::Default,
                        },
                    )
                });
                Some((label, selected, choice))
            })
            .collect();
        let active = self.live_output_choice();
        let rates = record
            .zip(shown)
            .map(|(record, shown)| {
                record
                    .rates_hz()
                    .map(|rate_hz| {
                        let choice = with_fixed_buffer(
                            catalog,
                            OutputChoice {
                                id: record.id.clone(),
                                rate_hz,
                                buffer: BufferChoice::Default,
                            },
                        );
                        (format!("{rate_hz} Hz"), shown.rate_hz == rate_hz, choice)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let buffers = record
            .zip(shown)
            .map(|(record, shown)| {
                record
                    .buffers(shown.rate_hz)
                    .filter(|buffer| matches!(buffer, BufferChoice::Fixed(_)))
                    .map(|buffer| {
                        let choice = OutputChoice {
                            buffer,
                            ..shown.clone()
                        };
                        (
                            output_copy::buffer(locale, buffer),
                            active
                                .as_ref()
                                .is_some_and(|active| active.buffer == buffer),
                            Some(choice),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let device_label = shown
            .and_then(|choice| catalog.label(&choice.id))
            .unwrap_or_else(|| SELECT_DEVICE.text(cx).to_owned());
        let rate_label = shown.map_or_else(|| "—".to_owned(), |c| format!("{} Hz", c.rate_hz));
        let buffer_label = active
            .as_ref()
            .map_or_else(|| "—".to_owned(), |c| output_copy::buffer(locale, c.buffer));
        settings_group(p)
            .child(choice_row(
                "live-output-device",
                OUTPUT.text(cx),
                device_label,
                devices,
                locked,
                Self::set_live_output,
                cx,
            ))
            .child(choice_row(
                "live-output-rate",
                RATE.text(cx),
                rate_label,
                rates,
                locked,
                Self::set_live_output,
                cx,
            ))
            .child(choice_row(
                "live-output-buffer",
                BUFFER.text(cx),
                buffer_label,
                buffers,
                locked,
                Self::set_live_output,
                cx,
            ))
            .when(self.live_needs_output(), |group| {
                group.child(
                    div()
                        .id("live-output-lost")
                        .role(Role::Alert)
                        .test_support()
                        .aria_label(OUTPUT_LOST.text(cx))
                        .whitespace_normal()
                        .text_color(p.danger)
                        .child(OUTPUT_LOST.text(cx)),
                )
            })
            .when(shown.is_some() && active.is_none(), |group| {
                group.child(
                    div()
                        .whitespace_normal()
                        .text_color(p.danger)
                        .child(OUTPUT_UNUSABLE.text(cx)),
                )
            })
    }

    fn render_live_microphone(&self, locked: bool, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let Some(audio) = &self.audio else {
            return div();
        };
        let locale = Locale::get(cx);
        let catalog = &audio.status.input_catalog;
        let output = self.live_output_choice();
        let chosen = self.live.devices.input.as_ref();
        let route = self.live.devices.route;
        let devices = catalog
            .devices
            .iter()
            .filter_map(|record| {
                let label = catalog.label(&record.id)?;
                let selected = chosen.is_some_and(|choice| choice.id() == &record.id);
                let choice = output.as_ref().and_then(|output| {
                    input_choice(catalog, &record.id, output.rate_hz, output.buffer)
                });
                Some((label, selected, choice))
            })
            .collect();
        let count = chosen.map_or(0, InputChoice::channels);
        let routes = (0..count)
            .map(InputRoute::Mono)
            .chain((1..count).map(|second| InputRoute::Stereo(second - 1, second)))
            .map(|item| (route_label(locale, item), route == Some(item), Some(item)))
            .collect();
        let buffers = chosen
            .zip(output.as_ref())
            .map(|(choice, output)| {
                choice
                    .available_buffers(catalog, output.rate_hz)
                    .map(|buffer| {
                        (
                            output_copy::buffer(locale, buffer),
                            choice.buffer() == buffer,
                            Some(InputChoice::new(
                                choice.id().clone(),
                                choice.channels(),
                                buffer,
                            )),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let device_label = chosen
            .and_then(|choice| catalog.label(choice.id()))
            .unwrap_or_else(|| SELECT_DEVICE.text(cx).to_owned());
        let route_text = route.map_or_else(
            || SELECT_CHANNEL.text(cx).to_owned(),
            |route| route_label(locale, route),
        );
        let buffer_label = chosen.map_or_else(
            || "—".to_owned(),
            |choice| output_copy::buffer(locale, choice.buffer()),
        );
        let gain = self.live.devices.mic_gain_db;
        let gain_text = format!("{gain:+.0} dB");
        let mic_on = self.live_mic_on();
        let waiting = self.live.devices.request.is_some();
        settings_group(p)
            .child(choice_row(
                "live-input-device",
                INPUT.text(cx),
                device_label,
                devices,
                locked,
                Self::set_live_input,
                cx,
            ))
            .child(choice_row(
                "live-input-channel",
                CHANNEL.text(cx),
                route_text,
                routes,
                locked,
                Self::set_live_route,
                cx,
            ))
            .child(choice_row(
                "live-input-buffer",
                BUFFER.text(cx),
                buffer_label,
                buffers,
                locked,
                Self::set_live_input,
                cx,
            ))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(div().w_24().child(MIC_GAIN.text(cx)))
                    .child(
                        button("live-mic-gain-down", "−")
                            .outline()
                            .tab_stop(true)
                            .accessibility_label(GAIN_DOWN.text(cx))
                            .disabled(gain <= GAIN_MIN_DB)
                            .on_click(cx.listener(|app, _, window, cx| {
                                let db = app.live.devices.mic_gain_db - 1.;
                                app.step_live_mic_gain(db, window, cx)
                            })),
                    )
                    .children(self.live.devices.gain_slider.as_ref().map(|slider| {
                        div()
                            .id("live-mic-gain")
                            .role(Role::Group)
                            .test_support()
                            .aria_label(MIC_GAIN.text(cx))
                            .aria_value(gain_text.clone())
                            .flex_1()
                            .min_w_24()
                            .child(Slider::new(&slider.state))
                    }))
                    .child(
                        button("live-mic-gain-up", "+")
                            .outline()
                            .tab_stop(true)
                            .accessibility_label(GAIN_UP.text(cx))
                            .disabled(gain >= GAIN_MAX_DB)
                            .on_click(cx.listener(|app, _, window, cx| {
                                let db = app.live.devices.mic_gain_db + 1.;
                                app.step_live_mic_gain(db, window, cx)
                            })),
                    )
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(gain_text),
                    )
                    .child(
                        button("live-mic-gain-reset", GAIN_RESET.text(cx))
                            .tab_stop(true)
                            .disabled(gain == 0.)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.step_live_mic_gain(0., window, cx)
                            })),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .id("live-mic-state")
                            .role(Role::Status)
                            .test_support()
                            .aria_label(self.live_mic_text(cx))
                            .flex_1()
                            .child(self.live_mic_text(cx)),
                    )
                    .child(
                        button(
                            "live-devices-mic",
                            if mic_on || waiting {
                                TURN_OFF.text(cx)
                            } else {
                                TURN_ON.text(cx)
                            },
                        )
                        .outline()
                        .tab_stop(true)
                        .on_click(cx.listener(|app, _, window, cx| {
                            let on = !app.live_mic_on() && app.live.devices.request.is_none();
                            app.live_request_mic(on, window, cx)
                        })),
                    ),
            )
    }

    /// Only what the engine reported: nothing is inferred from the choices above.
    fn render_live_telemetry(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let status = self.live.status.as_ref();
        let output = status.and_then(|status| status.output.as_ref());
        let input = status.and_then(|status| status.input.as_ref());
        let audio = self.audio.as_ref();
        let output_text = output.zip(audio).map_or_else(
            || NOT_OPEN.text(cx).to_owned(),
            |(output, audio)| {
                let id = &output.choice.id;
                let name = audio
                    .status
                    .catalog
                    .label(id)
                    .unwrap_or_else(|| id.to_string());
                let block = status
                    .and_then(|status| status.output_block_frames)
                    .map_or_else(|| "—".to_owned(), |frames| frames.to_string());
                format!(
                    "{name} · {} Hz · {block} frames · {} ch",
                    output.choice.rate_hz, output.channels
                )
            },
        );
        let input_text = input.zip(audio).map_or_else(
            || NOT_OPEN.text(cx).to_owned(),
            |(input, audio)| {
                let id = input.choice().id();
                let name = audio
                    .status
                    .input_catalog
                    .label(id)
                    .unwrap_or_else(|| id.to_string());
                let block = status
                    .and_then(|status| status.input_block_frames)
                    .map_or_else(|| "—".to_owned(), |frames| frames.to_string());
                format!(
                    "{name} · {} Hz · {block} frames · {} ch",
                    input.rate_hz(),
                    input.choice().channels()
                )
            },
        );
        let processing = status.and_then(LiveStatus::processing_latency);
        let round_trip = status.and_then(|s| s.measured_latency);
        let driver = |time: Option<Duration>| time.map_or_else(|| "—".to_owned(), milliseconds);
        let driver_times = format!(
            "{} / {}",
            driver(status.and_then(|s| s.input_latency)),
            driver(status.and_then(|s| s.output_latency))
        );
        let load = status
            .and_then(|s| {
                s.health
                    .load_percent
                    .map(|now| format!("{now:.1}% / {:.1}%", s.health.peak_percent))
            })
            .unwrap_or_else(|| UNMEASURED.text(cx).to_owned());
        let gaps = status.map(LiveStatus::interruptions);
        let hosts = status
            .into_iter()
            .flat_map(|s| s.slots.iter())
            .filter_map(|(_, slot)| slot.turnaround);
        let latency = |value: Option<Duration>, limit: Duration, over: Message| {
            value.map_or_else(
                || UNMEASURED.text(cx).to_owned(),
                |value| {
                    if value > limit {
                        format!("{} · {}", milliseconds(value), over.text(cx))
                    } else {
                        milliseconds(value)
                    }
                },
            )
        };
        let counts = status.map_or_else(
            || "—".to_owned(),
            |status| {
                format!(
                    "{} / {} / {}",
                    status.underruns, status.xruns, status.input_xruns
                )
            },
        );
        let fault = |id: &'static str, label: Message, error: &str| {
            div()
                .id(id)
                .role(Role::Alert)
                .test_support()
                .aria_label(format!("{}: {error}", label.text(cx)))
                .whitespace_normal()
                .text_color(p.danger)
                .child(format!("{}: {error}", label.text(cx)))
        };
        settings_group(p)
            .child(settings_readout(
                "live-actual-output",
                ACTUAL_OUTPUT.text(cx),
                output_text,
                p,
            ))
            .child(settings_readout(
                "live-actual-input",
                ACTUAL_INPUT.text(cx),
                input_text,
                p,
            ))
            .child(settings_readout(
                "live-driver-latency",
                DRIVER_TIMES.text(cx),
                driver_times,
                p,
            ))
            .child(settings_readout(
                "live-processing-latency",
                PROCESSING.text(cx),
                latency(processing, PROCESSING_BUDGET, OVER_PROCESSING),
                p,
            ))
            .child(settings_readout(
                "live-round-trip",
                ROUND_TRIP.text(cx),
                latency(round_trip, ROUND_TRIP_TARGET, OVER_ROUND_TRIP),
                p,
            ))
            .child(
                div()
                    .text_color(p.secondary)
                    .whitespace_normal()
                    .child(TIMING_NOTE.text(cx)),
            )
            .child(settings_readout(
                "live-audio-load",
                AUDIO_LOAD.text(cx),
                load,
                p,
            ))
            .child(
                div()
                    .text_color(p.secondary)
                    .whitespace_normal()
                    .child(LOAD_NOTE.text(cx)),
            )
            .when_some(hosts.clone().next(), |group, host| {
                let recent = hosts.clone().filter_map(|h| h.recent).max();
                let peak = hosts.clone().filter_map(|h| h.peak).max();
                group
                    .child(settings_readout(
                        "live-plugin-response",
                        HOST_TIME.text(cx),
                        format!(
                            "{} / {} / {}",
                            driver(recent),
                            driver(peak),
                            milliseconds(host.budget)
                        ),
                        p,
                    ))
                    .when(hosts.clone().any(|h| h.near_deadline()), |group| {
                        group.child(
                            div()
                                .text_color(p.warn)
                                .whitespace_normal()
                                .child(HOST_BUSY.text(cx)),
                        )
                    })
            })
            .when_some(gaps, |group, gaps| {
                group
                    .child(settings_readout(
                        "live-overruns",
                        DEADLINES.text(cx),
                        gaps.overruns.to_string(),
                        p,
                    ))
                    .child(settings_readout(
                        "live-monitor-gaps",
                        MONITOR_GAPS.text(cx),
                        format!("{} / {}", gaps.monitor, gaps.plugins),
                        p,
                    ))
                    .child(settings_readout(
                        "live-skipped-input",
                        DROPPED_INPUT.text(cx),
                        gaps.discarded_frames.to_string(),
                        p,
                    ))
                    .when(gaps.block_mismatches > 0, |group| {
                        group.child(settings_readout(
                            "live-block-mismatch",
                            BLOCK_CHANGES.text(cx),
                            gaps.block_mismatches.to_string(),
                            p,
                        ))
                    })
            })
            .child(settings_readout(
                "live-dropouts",
                DROPOUTS.text(cx),
                counts,
                p,
            ))
            .when_some(
                status.filter(|status| status.non_finite != 0),
                |group, status| {
                    group.child(settings_readout(
                        "live-non-finite",
                        NON_FINITE.text(cx),
                        status.non_finite.to_string(),
                        p,
                    ))
                },
            )
            .when_some(
                status.and_then(|status| status.error.as_deref()),
                |group, error| group.child(fault("live-output-error", OUTPUT_FAULT, error)),
            )
            .when_some(
                status.and_then(|status| status.input_error.as_deref()),
                |group, error| group.child(fault("live-input-error", INPUT_FAULT, error)),
            )
    }
}
