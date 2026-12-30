use std::{collections::BTreeMap, ops::Range, path::PathBuf, rc::Rc, time::Duration};

use anyhow::{Context as _, ensure};
use foil_audio::{
    FrameSchedule, InputAccess, InputAccessError, InputChoice, InputSetup, MidiInputRoute,
    MidiInputSource, OutputChoice, RecordSchedule, RecordingDestination, RecordingEnd, RecordingId,
    RecordingPhase, RecordingPlan, RecordingResult, TrackInput, recording::RecordingJournal,
};
use foil_project::{
    session::{Channel, ChannelId, Command, PcmFormat, SourceInfo, midi::MidiRecordMode},
    time::Time,
};
use gpui_kit::{Action, App, AppContext, Context, FocusHandle, Task, Window, WindowId, actions};

use crate::{
    arrange::FoilApp,
    document::RecoveryDir,
    messages::{Notice, display_path, print, recording as m, transport},
};

use super::{passes, probe, setup::SetupDraft};

actions!(
    foil_record,
    [
        AddAudioTrack,
        RecordingSetup,
        ToggleClick,
        ApplyRecordingSetup,
        CancelRecordingSetup
    ]
);

#[derive(Action, Clone, PartialEq)]
#[action(namespace = foil_record, no_json)]
pub(crate) struct StartRecording {
    pub(crate) keyboard: bool,
}

type AccessReceiver = async_channel::Receiver<Result<InputAccess, InputAccessError>>;

#[derive(Clone)]
pub(super) struct Settings {
    pub(super) midi_modes: MidiModes,
    pub(super) key_velocity: u8,
    pub(super) device: Option<InputChoice>,
    pub(super) tracks: BTreeMap<ChannelId, TrackInput>,
    pub(super) correction_frames: i32,
    pub(super) count_in: u8,
    pub(super) loop_range: Option<Range<Time>>,
    pub(super) punch: Option<Range<Time>>,
    pub(super) click: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            midi_modes: MidiModes::default(),
            key_velocity: 96,
            device: None,
            tracks: BTreeMap::new(),
            correction_frames: 0,
            count_in: 0,
            loop_range: None,
            punch: None,
            click: false,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct MidiModes([MidiRecordMode; 2]);

impl Default for MidiModes {
    fn default() -> Self {
        Self([
            MidiRecordMode::for_schedule(false),
            MidiRecordMode::for_schedule(true),
        ])
    }
}

impl MidiModes {
    pub(super) const fn get(self, looping: bool) -> MidiRecordMode {
        self.0[looping as usize]
    }

    pub(super) fn set(&mut self, looping: bool, mode: MidiRecordMode) {
        self.0[usize::from(looping)] = mode;
    }
}

impl Settings {
    pub(super) fn input(&self) -> Option<InputSetup> {
        Some(InputSetup::new(
            self.device.clone()?,
            self.tracks.values().copied().collect(),
            self.correction_frames,
        ))
    }

    pub(super) fn schedule(&self, start: Time) -> RecordSchedule {
        RecordSchedule::new(
            start,
            self.loop_range.clone(),
            self.punch.clone(),
            self.count_in,
            self.click,
        )
    }
}

#[derive(Clone, Copy)]
enum Intent {
    Record,
    Monitor(ChannelId),
}

#[derive(PartialEq, Eq)]
struct AccessScope {
    window: WindowId,
    origin: u64,
    revision: u64,
    input: InputChoice,
    midi: Option<MidiInputRoute>,
    output: OutputChoice,
    project: Option<PathBuf>,
}

struct PermissionRequest {
    token: Rc<()>,
    _task: Task<()>,
}

struct Run {
    id: RecordingId,
    window: WindowId,
    origin: u64,
    revision: u64,
    tracks: Vec<ChannelId>,
    midi_route: Option<MidiInputRoute>,
    midi_kept: Option<(Range<u64>, usize)>,
    schedule: FrameSchedule,
    rate_hz: u32,
    elapsed_frames: u64,
    finishing: bool,
    stop_requested: bool,
}

pub(super) struct StoppedReport {
    pub(super) detail: Notice,
    pub(super) recovery: Option<PathBuf>,
}

pub(crate) struct RecordingState {
    pub(super) settings: Settings,
    pub(super) draft: Option<SetupDraft>,
    pub(super) monitor: Option<ChannelId>,
    pub(super) restore: Option<FocusHandle>,
    pub(super) trap: FocusHandle,
    pub(super) report: Option<StoppedReport>,
    pub(super) report_open: bool,
    configured: bool,
    midi_arm: Option<ChannelId>,
    pub(super) midi_port_lost: bool,
    confirmed_parent: Option<PathBuf>,
    permission: Option<PermissionRequest>,
    run: Option<Run>,
    result_task: Option<Task<()>>,
    save_pending: bool,
    #[cfg(test)]
    pub(crate) access: Option<Box<dyn Fn() -> AccessReceiver>>,
}

impl RecordingState {
    pub(crate) fn new(cx: &App) -> Self {
        Self {
            settings: Settings::default(),
            draft: None,
            monitor: None,
            restore: None,
            trap: cx.focus_handle(),
            report: None,
            report_open: false,
            configured: false,
            midi_arm: None,
            midi_port_lost: false,
            confirmed_parent: None,
            permission: None,
            run: None,
            result_task: None,
            save_pending: false,
            #[cfg(test)]
            access: None,
        }
    }

    pub(crate) fn click(&self) -> bool {
        self.settings.click
    }

    pub(crate) fn track(&self, id: ChannelId) -> Option<TrackInput> {
        self.settings.tracks.get(&id).copied()
    }

    pub(crate) const fn midi_arm(&self) -> Option<ChannelId> {
        self.midi_arm
    }

    pub(crate) const fn key_velocity(&self) -> u8 {
        self.settings.key_velocity
    }

    pub(super) fn midi_reselected(
        &mut self,
        previous: Option<&MidiInputRoute>,
        route: &MidiInputRoute,
    ) {
        if previous.is_none_or(|old| {
            old.track != route.track || old.source != route.source || old.channel != route.channel
        }) {
            self.midi_arm = None;
        }
        self.midi_port_lost = false;
    }

    pub(super) fn apply(&mut self, settings: Settings, parent: Option<PathBuf>) {
        self.settings = settings;
        self.configured = true;
        self.confirmed_parent = parent;
    }

    pub(super) fn draft_settings(&self, playback_loop: Option<Range<Time>>) -> Settings {
        let mut settings = self.settings.clone();
        if !self.configured {
            settings.loop_range = playback_loop;
        }
        settings
    }

    fn request_access(&self) -> AccessReceiver {
        #[cfg(not(test))]
        return foil_audio::request_input_access();
        #[cfg(test)]
        {
            if let Some(access) = &self.access {
                return access();
            }
            let (tx, rx) = async_channel::bounded(1);
            tx.try_send(Err(InputAccessError::Denied))
                .expect("permission test channel is open");
            rx
        }
    }
}

impl FoilApp {
    pub(crate) fn add_audio_track(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.session.is_demo() && !self.composing(cx) {
            self.execute(Command::AddAudioTrack, window, cx);
        }
    }

    pub(crate) fn direct_monitor_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::component::button::Button> {
        use foil_audio::MonitoringMode;
        use gpui_kit::{Styled as _, component::Disableable as _};
        let audio = self.audio.as_ref()?;
        let status = &audio.status;
        let mode = status.monitoring_mode;
        let process = status.processing_block_frames;
        let device = crate::output::monitor_device_block(status);
        let enabled_monitor = status.monitoring
            || status
                .midi_input
                .as_ref()
                .is_some_and(|route| route.monitor);
        let available = enabled_monitor && process.zip(device).is_some_and(|(p, d)| p > d);
        let locale = crate::messages::Locale::get(cx);
        let colors = crate::theme::palette(cx);
        let tooltip = if !enabled_monitor {
            crate::messages::output::DIRECT_NEEDS_MONITOR.in_locale(locale)
        } else if !available {
            crate::messages::output::DIRECT_NEEDS_BLOCK.in_locale(locale)
        } else {
            crate::messages::output::monitor_mode(locale, mode)
        };
        let active = mode != MonitoringMode::Standard && enabled_monitor;
        let mut button = crate::arrange::button("mix-direct-monitor", "D")
            .accessibility_label(tooltip)
            .tooltip(tooltip)
            .tab_stop(true)
            .disabled(!available || self.recording_busy() || status.panic_latched)
            .toggled(active);
        if active {
            button = button
                .bg(if mode == MonitoringMode::HardwareDirect {
                    colors.accent
                } else {
                    colors.ok
                })
                .text_color(colors.on_signal);
        }
        let instruments = status.low_latency_instruments;
        Some(button.on_click(cx.listener(move |app, _, _, cx| {
            if let Some(frames) = process {
                let next = if active {
                    MonitoringMode::Standard
                } else {
                    MonitoringMode::NativeDirect
                };
                app.set_monitor_processing(next, frames, instruments, cx);
            }
        })))
    }

    pub(crate) fn recording_busy(&self) -> bool {
        self.recording.run.is_some()
    }

    pub(crate) fn recording_permission_pending(&self) -> bool {
        self.recording.permission.is_some()
    }

    pub(crate) fn recording_modal(&self) -> bool {
        self.recording.draft.is_some()
            || self.recording.monitor.is_some()
            || self.recording.report_open
    }

    pub(crate) fn refuse_during_recording(&mut self, cx: &mut Context<Self>) -> bool {
        if self.recording_busy() {
            self.recording_error(m::STOP_FIRST, cx);
            true
        } else {
            false
        }
    }

    pub(crate) fn recording_error(&mut self, message: impl Into<Notice>, cx: &mut Context<Self>) {
        self.error = Some(message.into());
        cx.notify();
    }

    pub(crate) fn defer_recording_save(&mut self, cx: &mut Context<Self>) {
        self.recording.save_pending = true;
        cx.notify();
    }

    pub(super) fn cancel_recording_permission(&mut self) {
        self.recording.permission = None;
    }

    pub(crate) fn recording_save_pending(&self) -> bool {
        self.recording.save_pending
    }

    pub(crate) fn recording_report_available(&self) -> bool {
        self.recording.report.is_some()
    }

    pub(crate) fn reset_recording(&mut self, cx: &App) {
        self.clear_input_monitors();
        let busy = self.recording_busy();
        if let Some(audio) = &mut self.audio
            && let Some(engine) = &mut audio.engine
        {
            engine.set_click(false);
            if !busy {
                let result = engine
                    .set_input(None)
                    .and_then(|()| engine.set_midi_input(None));
                if result.is_err() {
                    audio.record(result);
                }
            }
        }
        self.recording = RecordingState::new(cx);
    }

    pub(crate) fn reconcile_recording_tracks(&mut self) {
        let removed = self.recording.settings.tracks.len();
        // The kind of a track changes when an instrument is frozen, and again when that is undone.
        self.recording.settings.tracks.retain(|id, _| {
            self.session
                .channel(*id)
                .is_some_and(|channel| !channel.is_instrument())
        });
        let engine = self.audio.as_ref().and_then(|audio| audio.engine.as_ref());
        for (&id, input) in &mut self.recording.settings.tracks {
            if self.session.is_frozen(id) && (input.is_armed() || input.is_monitored()) {
                if let Some(engine) = engine {
                    engine.disable_monitor(id);
                }
                *input = TrackInput::new(id, input.route(), false, false);
                self.recording.permission = None;
            }
        }
        if self.recording.settings.tracks.len() != removed {
            self.recording.permission = None;
        }
        let plays_midi = |track| {
            self.session
                .channel(track)
                .is_some_and(|channel| channel.is_instrument())
        };
        if self
            .recording
            .midi_arm
            .is_some_and(|track| !plays_midi(track))
        {
            self.recording.midi_arm = None;
            self.recording.permission = None;
        }
        if self
            .midi_route()
            .is_some_and(|route| !plays_midi(route.track))
        {
            self.recording.midi_port_lost = false;
            if let Some(audio) = &mut self.audio
                && let Some(engine) = &mut audio.engine
            {
                let result = engine.set_midi_input(None);
                if result.is_err() {
                    audio.record(result);
                }
            }
        }
    }

    pub(crate) fn clear_input_monitors(&mut self) {
        self.recording.permission = None;
        self.recording.monitor = None;
        let engine = self.audio.as_ref().and_then(|audio| audio.engine.as_ref());
        for (&id, mapping) in &mut self.recording.settings.tracks {
            if mapping.is_monitored() {
                if let Some(engine) = engine {
                    engine.disable_monitor(id);
                }
                *mapping = TrackInput::new(id, mapping.route(), mapping.is_armed(), false);
            }
        }
        if let Some(draft) = &mut self.recording.draft {
            for (&id, mapping) in &mut draft.settings.tracks {
                *mapping = TrackInput::new(id, mapping.route(), mapping.is_armed(), false);
            }
        }
        if !self.recording.midi_port_lost
            && self.recording.run.as_ref().is_none_or(|run| run.finishing)
            && let Some(audio) = &mut self.audio
            && let Some(engine) = &mut audio.engine
            && let Some(mut route) = engine.midi_input().filter(|route| route.monitor).cloned()
        {
            route.monitor = false;
            let result = engine.set_midi_input(Some(route));
            if result.is_err() {
                audio.record(result);
            }
        }
    }

    pub(crate) fn update_recording_elapsed(&mut self) {
        if let (Some(run), Some(audio)) = (&mut self.recording.run, &self.audio)
            && audio.status.recording.id == Some(run.id)
        {
            run.elapsed_frames = audio.status.recording.elapsed_frames;
        }
    }

    pub(crate) fn recording_status(&self, cx: &App) -> Option<(String, String)> {
        let audio = self.audio.as_ref()?;
        let run = self.recording.run.as_ref();
        let status = &audio.status.recording;
        let (title, frames, rate) = if let Some(run) = run {
            let current = status.id == Some(run.id);
            let title = if run.finishing || run.stop_requested {
                m::FINISHING.text(cx).to_owned()
            } else {
                match current.then_some(status.phase) {
                    Some(RecordingPhase::CountingIn(beats)) => {
                        m::count_in_remaining(crate::messages::Locale::get(cx), beats)
                    }
                    Some(RecordingPhase::Preroll | RecordingPhase::WaitingForPunch) => {
                        m::WAITING_FOR_PUNCH.text(cx).to_owned()
                    }
                    Some(RecordingPhase::Recording(pass)) => {
                        m::recording_take(crate::messages::Locale::get(cx), pass)
                    }
                    Some(RecordingPhase::Finalizing) => m::FINISHING.text(cx).to_owned(),
                    _ => m::PREPARING.text(cx).to_owned(),
                }
            };
            (title, run.elapsed_frames, run.rate_hz)
        } else if audio.status.monitoring
            || audio
                .status
                .midi_input
                .as_ref()
                .is_some_and(|route| route.monitor)
        {
            return Some((m::MONITORING.text(cx).to_owned(), String::new()));
        } else if self.recording.permission.is_some() {
            return Some((m::MICROPHONE_ACCESS.text(cx).to_owned(), String::new()));
        } else {
            return None;
        };
        let elapsed = Duration::from_millis(frames.saturating_mul(1000) / u64::from(rate));
        let time = transport::elapsed_time(elapsed);
        Some((title, time))
    }

    pub(crate) fn recording_ranges(&self) -> (Option<Range<Time>>, Option<Range<Time>>) {
        if let Some(run) = &self.recording.run {
            let time = |range: Range<u64>| {
                Some(
                    Time::from_frames(range.start, run.rate_hz).ok()?
                        ..Time::from_frames(range.end, run.rate_hz).ok()?,
                )
            };
            (
                run.schedule.loop_range().and_then(time),
                run.schedule.punch().and_then(time),
            )
        } else {
            (
                self.recording.settings.loop_range.clone(),
                self.recording.settings.punch.clone(),
            )
        }
    }

    pub(crate) fn recorded_range(&self, track: ChannelId) -> Option<Range<Time>> {
        let run = self.recording.run.as_ref()?;
        let status = &self.audio.as_ref()?.status.recording;
        if status.id != Some(run.id) || !run.tracks.contains(&track) || status.recorded_frames == 0
        {
            return None;
        }
        let rate = run.rate_hz;
        let first = run.schedule.first_record_frame();
        let frames = run
            .schedule
            .pass_frames()
            .map_or(status.recorded_frames, |pass| {
                status.recorded_frames.min(pass)
            });
        Some(
            Time::from_frames(first, rate).ok()?
                ..Time::from_frames(first.checked_add(frames)?, rate).ok()?,
        )
    }

    pub(super) fn recording_destination(&self, cx: &App) -> Option<RecordingDestination> {
        Some(RecordingDestination::new(
            cx.try_global::<RecoveryDir>()?.0.clone()?,
            self.document.path.clone(),
        ))
    }

    pub(super) fn recording_parent(&self, cx: &App) -> Option<PathBuf> {
        let destination = self.recording_destination(cx)?;
        Some(
            RecordingJournal::new(destination.recovery_dir().to_owned())
                .destination_parent(destination.project()),
        )
    }

    pub(super) fn recording_output(&self) -> Option<OutputChoice> {
        let status = &self.audio.as_ref()?.status;
        status
            .actual
            .as_ref()
            .map(|config| config.choice.clone())
            .or_else(|| status.selected.clone())
            .or_else(|| foil_audio::default_output(&status.catalog).ok())
    }

    pub(super) fn recording_conflict(&self, cx: &App) -> bool {
        !self.allows_document()
            || self.exporting()
            || self.adjustments.dragging()
            || self.time.input_busy()
            || self.time.gesturing()
            || self.takes.link_open()
            || self.takes.swiping()
            || cx.has_active_drag()
    }

    pub(crate) fn toggle_click(&mut self, cx: &mut Context<Self>) {
        if self.session.is_demo() || self.composing(cx) || self.refuse_during_recording(cx) {
            return;
        }
        let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) else {
            return;
        };
        self.recording.settings.click = !self.recording.settings.click;
        engine.set_click(self.recording.settings.click);
        cx.notify();
    }

    pub(crate) fn monitoring_input(&self) -> bool {
        self.recording
            .settings
            .tracks
            .values()
            .any(TrackInput::is_monitored)
            || self.midi_route().is_some_and(|route| route.monitor)
    }

    /// Whether takes can go to `channel`.
    pub(crate) fn can_record(&self, channel: &Channel) -> bool {
        (channel.is_audio_track() || channel.is_instrument())
            && !self.session.is_frozen(channel.id())
    }

    pub(crate) fn toggle_track_arm(
        &mut self,
        track: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_demo() || self.refuse_during_recording(cx) || self.recording_modal() {
            return;
        }
        if self.transport.playing {
            self.recording_error(m::STOP_SETUP, cx);
            return;
        }
        if self.session.is_frozen(track) {
            self.recording_error(print::RECORDING_FROZEN, cx);
            return;
        }
        if self
            .session
            .channel(track)
            .is_some_and(|channel| channel.is_instrument())
        {
            if self.recording.midi_arm() == Some(track) {
                self.recording.midi_arm = None;
            } else if self.configured_midi_route(track).is_some() {
                self.recording.midi_arm = Some(track);
            } else {
                self.open_recording_setup(Some(track), window, cx);
                return;
            }
            self.recording.permission = None;
            self.error = None;
            cx.notify();
            return;
        }
        let Some(mapping) = self.recording.settings.tracks.get_mut(&track) else {
            self.open_recording_setup(Some(track), window, cx);
            return;
        };
        self.recording.permission = None;
        *mapping = TrackInput::new(
            track,
            mapping.route(),
            !mapping.is_armed(),
            mapping.is_monitored(),
        );
        self.error = None;
        cx.notify();
    }

    pub(crate) fn toggle_track_monitor(
        &mut self,
        track: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_frozen(track) {
            self.recording_error(print::RECORDING_FROZEN, cx);
            return;
        }
        if self
            .session
            .channel(track)
            .is_some_and(|channel| channel.is_instrument())
        {
            if self.recording_modal() || self.refuse_during_recording(cx) {
                return;
            }
            if self.configured_midi_route(track).is_some() {
                self.set_midi_monitor(track, !self.midi_monitored(track), cx);
            } else {
                self.open_recording_setup(Some(track), window, cx);
            }
            return;
        }
        if let Some(mapping) = self.recording.settings.tracks.get_mut(&track)
            && mapping.is_monitored()
        {
            if let Some(engine) = self.audio.as_ref().and_then(|audio| audio.engine.as_ref()) {
                engine.disable_monitor(track);
            }
            self.recording.permission = None;
            *mapping = TrackInput::new(track, mapping.route(), mapping.is_armed(), false);
            cx.notify();
            return;
        }
        if self.session.is_demo()
            || self.refuse_during_recording(cx)
            || self.recording.permission.is_some()
            || self.recording_modal()
        {
            return;
        }
        if self.transport.playing {
            self.recording_error(m::STOP_SETUP, cx);
        } else if self.recording_conflict(cx) {
            self.recording_error(m::BUSY, cx);
        } else if self.recording.track(track).is_none() {
            self.open_recording_setup(Some(track), window, cx);
        } else {
            self.recording.restore = window.focused(cx);
            self.recording.monitor = Some(track);
            self.recording.trap.focus(window, cx);
            cx.notify();
        }
    }

    pub(super) fn confirm_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(track) = self.recording.monitor {
            self.close_recording_overlay(window, cx);
            self.check_recording_permission(Intent::Monitor(track), window, cx);
        }
    }

    pub(crate) fn request_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_demo()
            || self.refuse_during_recording(cx)
            || self.recording.permission.is_some()
        {
            return;
        }
        if self.transport.playing {
            self.recording_error(m::STOP_PLAYBACK, cx);
            return;
        }
        if self.recording_conflict(cx) {
            self.recording_error(m::BUSY, cx);
            return;
        }
        let armed_midi = self.recording.midi_arm();
        let armed_wav = self
            .recording
            .settings
            .tracks
            .values()
            .any(TrackInput::is_armed);
        if armed_midi.is_some() && self.armed_midi_route().is_none() {
            self.open_recording_setup(armed_midi, window, cx);
            return;
        }
        if let Some(route) = self.armed_midi_route()
            && matches!(route.source, MidiInputSource::Port(_))
            && self.audio.as_ref().is_none_or(|audio| {
                audio
                    .status
                    .midi_input
                    .as_ref()
                    .is_none_or(|active| active.source != route.source)
            })
        {
            self.recording_error(m::MIDI_CONNECTING, cx);
            return;
        }
        if self.recording.settings.device.is_none() && (armed_wav || armed_midi.is_none()) {
            self.open_recording_setup(armed_midi, window, cx);
            return;
        }
        if !armed_wav && armed_midi.is_none() {
            self.recording_error(m::ARM_FIRST, cx);
            return;
        }
        match self.recording_parent(cx) {
            None => self.recording_error(m::NO_RECOVERY_FOLDER, cx),
            Some(parent) if Some(&parent) != self.recording.confirmed_parent.as_ref() => {
                self.open_recording_setup(armed_midi, window, cx);
            }
            Some(_) if armed_wav => self.check_recording_permission(Intent::Record, window, cx),
            Some(_) => match self.recording_output() {
                Some(output) => self.begin_recording(output.rate_hz, window, cx),
                None => self.recording_error(m::OUTPUT_FIRST, cx),
            },
        }
    }

    pub(crate) fn midi_route(&self) -> Option<&MidiInputRoute> {
        self.audio.as_ref()?.engine.as_ref()?.midi_input()
    }

    fn configured_midi_route(&self, track: ChannelId) -> Option<&MidiInputRoute> {
        self.midi_route()
            .filter(|route| route.track == track && !self.recording.midi_port_lost)
    }

    fn armed_midi_route(&self) -> Option<&MidiInputRoute> {
        self.configured_midi_route(self.recording.midi_arm()?)
    }

    pub(crate) fn midi_monitored(&self, track: ChannelId) -> bool {
        self.configured_midi_route(track)
            .is_some_and(|route| route.monitor)
            && self
                .audio
                .as_ref()
                .is_some_and(|audio| !audio.status.panic_latched)
    }

    pub(crate) fn set_midi_monitor(
        &mut self,
        track: ChannelId,
        enable: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut route) = self.configured_midi_route(track).cloned() else {
            return false;
        };
        if route.monitor == enable {
            return true;
        }
        let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) else {
            return false;
        };
        route.monitor = enable;
        if let Err(error) = engine.set_midi_input(Some(route)) {
            self.recording_error(Notice::detail(m::MIDI_INPUT_ERROR, error), cx);
            return false;
        }
        if enable {
            self.stop_piano_preview(cx);
        }
        self.release_performance_notes(cx);
        self.error = None;
        self.sync_audio_status(cx);
        self.ensure_audio_clock(cx);
        cx.notify();
        true
    }

    pub(crate) fn midi_recording_mode(&self) -> Option<MidiRecordMode> {
        if let Some(run) = &self.recording.run {
            return run.midi_route.as_ref().map(|route| route.mode);
        }
        self.midi_route()?;
        Some(
            self.recording
                .settings
                .midi_modes
                .get(self.recording.settings.loop_range.is_some()),
        )
    }

    pub(crate) fn observe_midi_fault(&mut self, cx: &mut Context<Self>) {
        let Some(audio) = &self.audio else { return };
        let Some(error) = audio.status.midi_last_error.clone() else {
            return;
        };
        let Some(route) = self.midi_route() else {
            return;
        };
        if matches!(route.source, MidiInputSource::Port(_)) && audio.status.midi_input.is_none() {
            if !self.recording.midi_port_lost {
                self.recording.midi_port_lost = true;
                self.recording.midi_arm = None;
                self.cancel_recording_permission();
                self.release_performance_notes(cx);
                self.recording_error(Notice::detail(m::MIDI_PORT_LOST, error), cx);
            }
        } else {
            self.release_performance_notes(cx);
            self.recording_error(Notice::detail(m::MIDI_INPUT_ERROR, error), cx);
        }
    }

    fn access_scope(&self, window: &Window) -> Option<AccessScope> {
        Some(AccessScope {
            window: window.window_handle().window_id(),
            origin: self.session.origin(),
            revision: self.session.revision(),
            input: self.recording.settings.device.clone()?,
            midi: self.armed_midi_route().cloned(),
            output: self.recording_output()?,
            project: self.document.path.clone(),
        })
    }

    fn check_recording_permission(
        &mut self,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.access_scope(window) else {
            self.recording_error(m::OUTPUT_FIRST, cx);
            return;
        };
        if self.transport.playing || self.recording_conflict(cx) {
            self.recording_error(m::BUSY, cx);
            return;
        }
        let Some(audio) = self.audio.as_ref().filter(|audio| audio.project_ready) else {
            self.recording_error(transport::AUDIO_UNAVAILABLE, cx);
            return;
        };
        if audio.status.panic_latched {
            self.recording_error(crate::messages::output::MUTED, cx);
            return;
        }
        if let Err(error) = foil_audio::resolve_input(
            &audio.status.input_catalog,
            &scope.input,
            scope.output.rate_hz,
        ) {
            self.recording_error(Notice::detail(m::INPUT_ERROR, error), cx);
            return;
        }
        let answer = self.recording.request_access();
        let token = Rc::new(());
        let task_token = Rc::clone(&token);
        self.error = None;
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = answer.recv().await;
            view.update_in(cx, |app, window, cx| {
                if !app
                    .recording
                    .permission
                    .as_ref()
                    .is_some_and(|pending| Rc::ptr_eq(&pending.token, &task_token))
                {
                    return;
                }
                app.recording.permission = None;
                if app.access_scope(window).as_ref() != Some(&scope)
                    || app.transport.playing
                    || app.recording_conflict(cx)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Ok(InputAccess::Ready)) => match intent {
                        Intent::Record => app.begin_recording(scope.output.rate_hz, window, cx),
                        Intent::Monitor(track) => app.enable_input_monitor(track, cx),
                    },
                    Ok(Ok(InputAccess::PromptGranted)) => {
                        app.recording_error(m::PERMISSION_READY, cx)
                    }
                    Ok(Err(error)) => {
                        app.recording_error(Notice::detail(m::INPUT_ERROR, error), cx)
                    }
                    Err(_) => app.recording_error(m::ACCESS_INTERRUPTED, cx),
                }
            })
            .ok();
        });
        self.recording.permission = Some(PermissionRequest { token, _task: task });
        cx.notify();
    }

    fn enable_input_monitor(&mut self, track: ChannelId, cx: &mut Context<Self>) {
        let settings = &self.recording.settings;
        let Some(device) = settings.device.clone() else {
            return;
        };
        let Some(mapping) = self.recording.track(track) else {
            return;
        };
        let enabled = TrackInput::new(track, mapping.route(), mapping.is_armed(), true);
        let setup = InputSetup::new(
            device,
            settings
                .tracks
                .values()
                .map(|item| {
                    if item.track() == track {
                        enabled
                    } else {
                        *item
                    }
                })
                .collect(),
            settings.correction_frames,
        );
        let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) else {
            return;
        };
        match engine.set_input(Some(setup)) {
            Ok(()) => {
                self.recording.settings.tracks.insert(track, enabled);
                self.sync_audio_status(cx);
                self.ensure_audio_clock(cx);
                cx.notify();
            }
            Err(error) => self.recording_error(Notice::detail(m::INPUT_ERROR, error), cx),
        }
    }

    fn begin_recording(&mut self, rate_hz: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(destination) = self.recording_destination(cx) else {
            self.recording_error(m::NO_RECOVERY_FOLDER, cx);
            return;
        };
        let input = self
            .recording
            .settings
            .input()
            .filter(|input| input.tracks().iter().any(TrackInput::is_armed));
        let midi = self.armed_midi_route().cloned().map(|mut route| {
            route.mode = self
                .recording
                .settings
                .midi_modes
                .get(self.recording.settings.loop_range.is_some());
            route
        });
        let midi_track = midi.as_ref().map(|route| route.track);
        self.stop_piano_preview(cx);
        let Some(audio) = self.audio.as_mut().filter(|audio| audio.project_ready) else {
            self.recording_error(transport::AUDIO_UNAVAILABLE, cx);
            return;
        };
        let Some(engine) = &mut audio.engine else {
            return;
        };
        let tracks = input
            .iter()
            .flat_map(|input| input.tracks())
            .filter(|track| track.is_armed())
            .map(TrackInput::track)
            .chain(midi_track)
            .collect();
        let schedule = self.recording.settings.schedule(audio.status.position());
        let started = schedule
            .compile(self.session.tempo(), rate_hz)
            .and_then(|frames| {
                let plan = match (input, midi.clone()) {
                    (Some(input), midi) => {
                        let plan = RecordingPlan::new(&self.session, input, schedule, destination)?;
                        if let Some(midi) = midi {
                            plan.with_midi(midi)?
                        } else {
                            plan
                        }
                    }
                    (None, Some(midi)) => {
                        RecordingPlan::midi(&self.session, midi, schedule, destination)?
                    }
                    (None, None) => {
                        return Err(foil_audio::AudioError::Plan(
                            "Arm a track before recording.",
                        ));
                    }
                };
                let id = engine.start_recording(plan)?;
                Ok((id, frames))
            });
        match started {
            Ok((id, schedule)) => {
                self.recording.run = Some(Run {
                    id,
                    window: window.window_handle().window_id(),
                    origin: self.session.origin(),
                    revision: self.session.revision(),
                    tracks,
                    midi_route: midi,
                    midi_kept: None,
                    schedule,
                    rate_hz,
                    elapsed_frames: 0,
                    finishing: false,
                    stop_requested: false,
                });
                audio.follow = audio.follow_enabled;
                self.mastering.interrupt_for_recording();
                self.cancel_listening_preparation();
                if midi_track == Some(self.selected) && self.keyboard_performance() {
                    self.focus_performance(window, cx);
                }
                self.sync_audio_status(cx);
                self.ensure_audio_clock(cx);
                cx.notify();
            }
            Err(error) => self.recording_error(Notice::detail(m::INPUT_ERROR, error), cx),
        }
    }

    pub(crate) fn stop_live_recording(&mut self, cx: &mut Context<Self>) -> bool {
        if self.recording.run.is_some() {
            self.release_performance_notes(cx);
            let run = self
                .recording
                .run
                .as_mut()
                .expect("recording run is present");
            if !run.stop_requested && !run.finishing {
                run.stop_requested = true;
                if let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) {
                    engine.stop_recording();
                }
                cx.notify();
            }
            true
        } else if self.recording.permission.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(crate) fn receive_recording_result(
        &mut self,
        result: RecordingResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self
            .recording
            .run
            .as_mut()
            .filter(|run| run.id == result.id)
        else {
            return;
        };
        run.finishing = true;
        run.midi_kept = super::midi_kept_range(&result.midi_passes);
        self.release_performance_notes(cx);
        let normal = matches!(
            result.end,
            RecordingEnd::Stopped | RecordingEnd::ScheduleEnded | RecordingEnd::SizeLimitReached
        );
        if !normal {
            self.clear_input_monitors();
            self.report_stopped(&result, m::end_reason(&result.end), cx);
            self.finish_recording(window, cx);
            return;
        }
        let longer_originals = result.midi_frames.is_some_and(|frames| {
            !result.files.is_empty()
                && (frames > result.common_frames
                    || result
                        .files
                        .iter()
                        .any(|file| file.frames > result.common_frames))
        });
        if result.common_frames == 0 && result.midi_passes.is_empty() {
            // Empty runs are removed by the engine; disjoint mixed inputs are not empty.
            if longer_originals {
                self.report_stopped(&result, m::NO_COMMON_RANGE.into(), cx);
            }
            self.finish_recording(window, cx);
            return;
        }
        if !self.result_matches(&result, window) {
            self.report_stopped(&result, m::RESULT_CHANGED.into(), cx);
            self.finish_recording(window, cx);
            return;
        }
        let checked = cx.background_spawn(async move {
            let sources = probe_live(&result);
            (result, sources)
        });
        self.recording.result_task = Some(cx.spawn_in(window, async move |view, cx| {
            let (mut result, sources) = checked.await;
            let Ok(persist) = view.update_in(cx, |app, window, cx| {
                if !app
                    .recording
                    .run
                    .as_ref()
                    .is_some_and(|run| run.id == result.id)
                {
                    return None;
                }
                if !app.result_matches(&result, window) {
                    app.report_stopped(&result, m::RESULT_CHANGED.into(), cx);
                    app.finish_recording(window, cx);
                    return None;
                }
                let recoverable = result.registration.is_some();
                let persist = (|| -> Result<_, Notice> {
                    let failure = |error: anyhow::Error| Notice::detail(m::FINISH_ERROR, error);
                    let sources = sources.map_err(failure)?;
                    let passes = passes::ordered(
                        result.passes.iter().copied(),
                        std::mem::take(&mut result.midi_passes),
                        result.rate_hz,
                        &sources,
                    )
                    .map_err(failure)?;
                    app.apply_recording_passes(passes, window, cx)?;
                    let registration = result
                        .registration
                        .take()
                        .context("Missing recording registration")
                        .map_err(failure)?;
                    let snapshot = app
                        .session
                        .to_project_file()
                        .map_err(|error| failure(error.into()))?;
                    let project = app.document.path.clone();
                    app.document
                        .persist_recording_snapshot(snapshot, project.as_deref(), registration, cx)
                        .map_err(crate::document::RecordingSnapshotFailure::notice)
                })();
                match persist {
                    Ok(persist) => Some(persist),
                    Err(error) => {
                        app.show_stopped(&result, error, recoverable, cx);
                        if app.session.revision() != result.revision {
                            app.schedule_autosave(window, cx);
                        }
                        app.finish_recording(window, cx);
                        None
                    }
                }
            }) else {
                return;
            };
            let Some(persist) = persist else {
                return;
            };
            let persisted = persist.recv().await;
            view.update_in(cx, |app, window, cx| {
                if !app
                    .recording
                    .run
                    .as_ref()
                    .is_some_and(|run| run.id == result.id)
                {
                    return;
                }
                match persisted {
                    Ok(Ok(())) if longer_originals => {
                        app.show_stopped(&result, m::COMMON_RANGE.into(), false, cx);
                    }
                    Ok(Ok(()))
                        if result.end == RecordingEnd::SizeLimitReached
                            || result.midi_frames.is_some() =>
                    {
                        app.show_stopped(&result, m::end_reason(&result.end), false, cx);
                    }
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => app.show_stopped(&result, error.notice(), true, cx),
                    Err(_) => app.show_stopped(&result, m::SNAPSHOT_UNCONFIRMED.into(), true, cx),
                }
                app.finish_recording(window, cx);
            })
            .ok();
        }));
        cx.notify();
    }

    fn result_matches(&self, result: &RecordingResult, window: &Window) -> bool {
        self.recording.run.as_ref().is_some_and(|run| {
            run.id == result.id
                && run.window == window.window_handle().window_id()
                && run.origin == result.origin
                && self.session.origin() == run.origin
                && run.revision == result.revision
                && self.session.revision() == run.revision
                && result.files.len() + usize::from(run.midi_route.is_some()) == run.tracks.len()
                && run.tracks.iter().all(|&track| {
                    self.session.channel(track).is_some()
                        && (run
                            .midi_route
                            .as_ref()
                            .is_some_and(|route| route.track == track)
                            || result.files.iter().any(|file| file.track.track() == track))
                })
                && result.midi_passes.iter().all(|pass| {
                    run.midi_route
                        .as_ref()
                        .is_some_and(|route| route.track == pass.track)
                })
        })
    }

    fn finish_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording.run = None;
        self.recording.result_task = None;
        if self
            .error
            .as_ref()
            .is_some_and(|error| error.is(m::STOP_FIRST))
        {
            self.error = None;
        }
        self.sync_audio_status(cx);
        self.reconcile_audio_loop(cx);
        self.refresh_waveforms(window);
        if std::mem::take(&mut self.recording.save_pending) {
            self.save_project(false, None, window, cx);
        }
        cx.notify();
    }

    fn report_stopped(&mut self, result: &RecordingResult, cause: Notice, cx: &mut Context<Self>) {
        self.show_stopped(result, cause, result.registration.is_some(), cx);
    }

    fn show_stopped(
        &mut self,
        result: &RecordingResult,
        cause: Notice,
        recoverable: bool,
        cx: &mut Context<Self>,
    ) {
        let directory = result.directory.clone();
        let rate_hz = result.rate_hz;
        let files: Vec<_> = result
            .files
            .iter()
            .map(|file| {
                let track = file.track.track();
                let name = self
                    .session
                    .channel(track)
                    .map(|channel| channel.name().to_owned());
                (track, name, file.frames, file.path.clone())
            })
            .collect();
        let midi_kept = self
            .recording
            .run
            .as_ref()
            .and_then(|run| run.midi_kept.clone());
        let midi = result
            .midi_frames
            .zip(
                self.recording
                    .run
                    .as_ref()
                    .and_then(|run| run.midi_route.clone()),
            )
            .map(|(frames, route)| {
                let name = self
                    .session
                    .channel(route.track)
                    .map(|channel| channel.name().to_owned());
                (frames, route, name)
            });
        let tempo = self.session.tempo().clone();
        self.recording.report = Some(StoppedReport {
            detail: Notice::formatted(move |locale| {
                use std::fmt::Write as _;
                let cause = cause.in_locale(locale);
                let mut detail = format!("{cause}\n\n{}", m::original_location(locale, &directory));
                for (track, name, frames, path) in &files {
                    let name = name.as_deref().map_or_else(
                        || std::borrow::Cow::Owned(m::track_id(locale, *track)),
                        std::borrow::Cow::Borrowed,
                    );
                    write!(
                        detail,
                        "\n\n{name} · {}\n{}",
                        m::preserved(locale, *frames, rate_hz),
                        display_path(path)
                    )
                    .expect("writing to a string cannot fail");
                }
                if let Some((frames, route, name)) = &midi {
                    let name = name.as_deref().map_or_else(
                        || std::borrow::Cow::Owned(m::track_id(locale, route.track)),
                        std::borrow::Cow::Borrowed,
                    );
                    write!(
                        detail,
                        "\n\n{name} · {}\n{}",
                        m::midi_summary(locale, &route.source, route.mode),
                        m::preserved(locale, *frames, rate_hz)
                    )
                    .expect("writing to a string cannot fail");
                    if let Some((pulses, count)) = &midi_kept {
                        let bar = |pulse| {
                            let position = tempo.position(pulse);
                            let subdivision = tempo.meter_at(pulse).beat_pulses() / 4;
                            let offset = u64::from(position.offset());
                            let label = transport::bar_position(
                                position.bar() as usize,
                                usize::from(position.beat()),
                                (offset / subdivision) as usize + 1,
                            );
                            let offset = offset % subdivision;
                            if offset == 0 {
                                label
                            } else {
                                format!("{label}+{offset}")
                            }
                        };
                        write!(
                            detail,
                            "\n{}",
                            m::midi_preserved(locale, &bar(pulses.start), &bar(pulses.end), *count)
                        )
                        .expect("writing to a string cannot fail");
                    }
                }
                detail
            }),
            recovery: recoverable.then(|| result.directory.clone()),
        });
        cx.notify();
    }
}

fn probe_live(result: &RecordingResult) -> anyhow::Result<Vec<(ChannelId, SourceInfo)>> {
    ensure!(
        !result.passes.is_empty() || !result.midi_passes.is_empty(),
        "The recording contains no passes to apply."
    );
    result
        .files
        .iter()
        .map(|file| {
            let (id, source) = probe(file)?;
            ensure!(
                file.finalized
                    && source.total_frames() >= result.common_frames
                    && source.channels() == file.track.channels()
                    && source.rate_hz() == result.rate_hz
                    && source.format() == PcmFormat::F32,
                "The preserved file does not match the recording format: {}",
                display_path(&file.path)
            );
            Ok((id, source))
        })
        .collect()
}
