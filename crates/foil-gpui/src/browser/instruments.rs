use std::{collections::HashMap, sync::Arc};

use foil_audio::{
    EffectFailureKind,
    plugin::{
        self, BundleProblem, ChainConfig, ChainWorker, FactoryPreset, PluginInfo, PluginKind,
        ScanMode, UnitSpec,
    },
};
use foil_project::session::{
    ChannelId, DeviceId,
    midi::{MidiClipInput, MidiEdit, PIANO_NAME},
    routing::{PluginKey, PluginState, RoutingOp},
};
use gpui_kit::{
    base::TestSupportExt,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};

use super::{
    BrowserTab, FoilApp, InstrumentDrag, PluginRequest, Side, StudioIcon, browser_detail,
    browser_info, browser_row, button, column, copy, plugin_id,
    plugins::{self, Found},
    row,
};
use crate::{
    layout::{BROWSER_INFO_HEIGHT, BROWSER_INSET, Dock},
    messages::{self, Locale, Message, Notice, mixer as mixer_copy},
    theme::{palette, unit},
};

type Stamp = (u64, u64);

struct Target {
    track: ChannelId,
    device: Option<DeviceId>,
    stamp: Stamp,
    focus: FocusHandle,
    side: Option<Side>,
    tab: BrowserTab,
    dock: Option<Dock>,
    arrange: bool,
}

#[derive(Default)]
enum Mode {
    #[default]
    Add,
    Replace(Target),
    Presets(Target),
}

impl Mode {
    fn target(&self) -> Option<&Target> {
        match self {
            Self::Add => None,
            Self::Replace(target) | Self::Presets(target) => Some(target),
        }
    }
}

struct Scan {
    stamp: Stamp,
    request: PluginRequest,
}

struct Preparation {
    stamp: Stamp,
    name: SharedString,
    stage: Message,
    request: PluginRequest,
}

struct Failure {
    kind: EffectFailureKind,
    reason: Notice,
    skipped: bool,
    retry: Option<(Stamp, InstrumentIntent)>,
}

impl Failure {
    fn blocked(&self) -> bool {
        self.skipped || self.kind == EffectFailureKind::Crash
    }

    fn label(&self) -> Message {
        if self.skipped {
            mixer_copy::SKIPPED
        } else {
            match self.kind {
                EffectFailureKind::Crash => copy::QUARANTINED_INSTRUMENT,
                EffectFailureKind::Authorization => copy::AWAITING_AUTHORIZATION,
                EffectFailureKind::Render => mixer_copy::INSTRUMENT_FAILED,
                kind => mixer_copy::effect_failure(kind),
            }
        }
    }
}

pub(super) struct Instruments {
    pub(super) entries: Vec<PluginInfo>,
    pub(super) focus: HashMap<Option<PluginKey>, FocusHandle>,
    scan: Option<Scan>,
    scanned: bool,
    scan_error: Option<Notice>,
    problems: Vec<BundleProblem>,
    failures: HashMap<PluginKey, Failure>,
    preparation: Option<Preparation>,
    serial: u64,
    opening: Option<u64>,
    committing: bool,
    mode: Mode,
    cancel_focus: FocusHandle,
    presets: Option<Vec<FactoryPreset>>,
    preset_focus: HashMap<i64, FocusHandle>,
    preset_selected: Option<i64>,
    preset_scroll: UniformListScrollHandle,
}

impl Instruments {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            entries: Vec::new(),
            focus: HashMap::from([(None, cx.focus_handle().tab_stop(true))]),
            scan: None,
            scanned: false,
            scan_error: None,
            problems: Vec::new(),
            failures: HashMap::new(),
            preparation: None,
            serial: 0,
            opening: None,
            committing: false,
            mode: Mode::Add,
            cancel_focus: cx.focus_handle().tab_stop(true),
            presets: None,
            preset_focus: HashMap::new(),
            preset_selected: None,
            preset_scroll: UniformListScrollHandle::new(),
        }
    }

    pub(super) fn adding(&self) -> bool {
        matches!(self.mode, Mode::Add)
    }

    pub(super) fn presets(&self) -> bool {
        matches!(self.mode, Mode::Presets(_))
    }

    pub(super) fn focus_choice(&self, window: &mut Window, cx: &mut App) -> bool {
        if self.adding() {
            return false;
        }
        self.cancel_focus.focus(window, cx);
        true
    }

    pub(super) fn can_drag(&self, key: Option<&PluginKey>) -> bool {
        self.adding() && !self.busy() && key.is_none_or(|key| !self.blocked(key))
    }

    fn busy(&self) -> bool {
        self.opening.is_some() || self.preparation.is_some()
    }

    fn blocked(&self, key: &PluginKey) -> bool {
        self.failures.get(key).is_some_and(Failure::blocked)
    }

    fn next_serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    fn entry(&self, key: &PluginKey) -> Option<&PluginInfo> {
        self.entries.iter().find(|entry| entry.key == *key)
    }

    fn install(&mut self, entries: Vec<PluginInfo>, cx: &App) {
        let mut old = std::mem::take(&mut self.focus);
        let piano = old.remove(&None).expect("built-in instrument focus");
        self.focus = entries
            .iter()
            .map(|entry| {
                let key = Some(entry.key.clone());
                let focus = old
                    .remove(&key)
                    .unwrap_or_else(|| cx.focus_handle().tab_stop(true));
                (key, focus)
            })
            .collect();
        self.focus.insert(None, piano);
        self.entries = entries;
    }

    fn install_search(&mut self, mut found: Found, cx: &App) {
        found.keep_listed_units(std::mem::take(&mut self.entries));
        self.scanned = true;
        self.problems = found.problems;
        self.scan_error = found
            .au_error
            .map(|error| Notice::detail(copy::AU_SCAN_FAILED, error));
        self.install(found.plugins, cx);
    }

    fn clear_presets(&mut self) {
        self.presets = None;
        self.preset_focus.clear();
        self.preset_selected = None;
    }
}

enum InstrumentIntent {
    Add(PluginKey, MidiClipInput),
    Replace(ChannelId, Option<PluginKey>),
    ListPresets(ChannelId, DeviceId),
    ApplyPreset(ChannelId, DeviceId, i64),
}

impl InstrumentIntent {
    fn stage(&self) -> Message {
        match self {
            Self::Add(..) | Self::Replace(..) => copy::PREPARING_INSTRUMENT,
            Self::ListPresets(..) => copy::READING_PRESETS,
            Self::ApplyPreset(..) => copy::PREPARING_PRESET,
        }
    }

    fn error(&self) -> Message {
        match self {
            Self::Add(..) | Self::Replace(..) => copy::INSTRUMENT_PREPARATION_FAILED,
            Self::ListPresets(..) => copy::PRESETS_FAILED,
            Self::ApplyPreset(..) => copy::PRESET_FAILED,
        }
    }
}

#[derive(Clone, Copy)]
enum HostAction {
    Capture,
    List,
    Select(i64),
}

enum Prepared {
    State(Arc<[u8]>),
    Presets(Vec<FactoryPreset>),
}

impl HostAction {
    fn prepare(
        self,
        key: PluginKey,
        bytes: Arc<[u8]>,
        config: ChainConfig,
        cancel: &plugin::Cancellation,
    ) -> Result<Prepared, plugin::Error> {
        let spec = UnitSpec::new(key.clone(), bytes);
        let mut worker = ChainWorker::prepare_cancellable(&[spec], config, cancel)?;
        let result = match self {
            Self::Capture => Prepared::State(worker.state(0)?),
            Self::List => Prepared::Presets(worker.factory_presets()?),
            Self::Select(number) => Prepared::State(worker.select_factory_preset(number)?),
        };
        worker.close()?;
        if let (Self::Select(_), Prepared::State(bytes)) = (self, &result) {
            plugin::probe_cancellable(&UnitSpec::new(key, bytes.clone()), config, cancel)?;
        }
        Ok(result)
    }
}

impl FoilApp {
    fn instrument_stamp(&self) -> Stamp {
        (self.session.origin(), self.session.revision())
    }

    fn instruments_shown(&self, window: &Window) -> bool {
        !self.session.is_demo()
            && self.browser.active == BrowserTab::Instruments
            && self.panels.side == Some(Side::Browser)
            && self.layout(window).show_side
    }

    fn instrument_unavailable(&self) -> Option<Message> {
        if self.recording_busy() {
            Some(copy::STOP_INSTRUMENT_RECORDING)
        } else if self.has_music_comparison()
            || self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.status.audition.is_some())
        {
            Some(copy::CLOSE_INSTRUMENT_COMPARISON)
        } else if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.status.panic_latched)
        {
            Some(copy::RESUME_INSTRUMENT_OUTPUT)
        } else {
            None
        }
    }

    fn instrument_mutation_allowed(&self, cx: &App) -> bool {
        self.allows_midi_creation()
            && !self.composing(cx)
            && !self.browser_picker_open()
            && !self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.plugin_flush_pending())
            && self.instrument_unavailable().is_none()
    }

    fn target_matches(&self, target: &Target) -> bool {
        target.stamp == self.instrument_stamp()
            && self.session.channel(target.track).is_some_and(|channel| {
                channel.is_instrument() && channel.instrument_device() == target.device
            })
            && target.device.is_none_or(|device| {
                !self
                    .audio
                    .as_ref()
                    .is_some_and(|audio| audio.plugin_editor_open(device))
            })
    }

    fn cancel_instrument_requests(&mut self) {
        let state = &mut self.browser.instruments;
        state.scan = None;
        state.preparation = None;
        if !state.adding() {
            state.mode = Mode::Add;
            state.clear_presets();
        }
    }

    pub(crate) fn hide_instruments(&mut self) {
        self.cancel_instrument_requests();
        self.browser.instruments.opening = None;
    }

    pub(crate) fn reset_instruments_project(&mut self) {
        self.hide_instruments();
        // Quarantine belongs to the component; the retry's destination belongs to this song.
        for failure in self.browser.instruments.failures.values_mut() {
            failure.retry = None;
        }
    }

    pub(crate) fn refresh_instruments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.instruments.committing {
            // The chooser's own commit changes the stamp; its caller handles completion.
            return;
        }
        if !self.instruments_shown(window) {
            // A slot's close/flush can edit the document before the chooser is shown.
            self.cancel_instrument_requests();
            return;
        }
        if self
            .browser
            .instruments
            .mode
            .target()
            .is_some_and(|target| !self.target_matches(target))
        {
            self.error = Some(copy::INSTRUMENT_TARGET_CHANGED.into());
            self.finish_instrument_choice(window, cx);
            return;
        }
        let stamp = self.instrument_stamp();
        let state = &mut self.browser.instruments;
        if state
            .preparation
            .as_ref()
            .is_some_and(|pending| pending.stamp != stamp)
        {
            state.preparation = None;
        }
        let stale_scan = state.scan.as_ref().is_some_and(|scan| scan.stamp != stamp);
        if stale_scan {
            state.scan = None;
        }
        let initial_scan = !state.scanned && state.scan_error.is_none();
        if !state.presets() && (stale_scan || initial_scan) && state.scan.is_none() {
            self.scan_instruments(ScanMode::Changed, window, cx);
        }
    }

    fn rescan_instruments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scan_instruments(ScanMode::RetryFailed, window, cx);
    }

    fn scan_instruments(&mut self, mode: ScanMode, window: &mut Window, cx: &mut Context<Self>) {
        if !self.instruments_shown(window) {
            return;
        }
        let stamp = self.instrument_stamp();
        let state = &mut self.browser.instruments;
        if state.scan.is_some() || state.presets() {
            return;
        }
        let serial = state.next_serial();
        let cancel = plugin::Cancellation::default();
        let request = cancel.clone();
        let work = cx
            .background_spawn(async move { plugins::find(PluginKind::Instrument, mode, &request) });
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            view.update_in(cx, |app, window, cx| {
                if !app
                    .browser
                    .instruments
                    .scan
                    .as_ref()
                    .is_some_and(|scan| scan.request.serial == serial)
                {
                    return;
                }
                app.browser.instruments.scan = None;
                if !app.instruments_shown(window) || app.browser.instruments.presets() {
                    return;
                }
                if app.instrument_stamp() != stamp {
                    app.scan_instruments(mode, window, cx);
                    return;
                }
                match result {
                    Ok(found) => app.accept_instruments(found, cx),
                    Err(error) => {
                        app.browser.instruments.scan_error =
                            Some(Notice::detail(copy::AU_SCAN_FAILED, error));
                    }
                }
                cx.notify();
            })
            .ok();
        });
        state.scan_error = None;
        state.scan = Some(Scan {
            stamp,
            request: PluginRequest {
                serial,
                cancel,
                _task: task,
            },
        });
        cx.notify();
    }

    pub(super) fn accept_instruments(&mut self, found: Found, cx: &App) {
        let browser = &mut self.browser;
        browser.instruments.scan = None;
        browser.instruments.install_search(found, cx);
        browser.catalogue.reconcile_instruments(
            &mut browser.tabs[BrowserTab::Instruments as usize],
            &browser.instruments.entries,
        );
    }

    pub(crate) fn choose_instrument(
        &mut self,
        track: ChannelId,
        presets: bool,
        focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.instrument_mutation_allowed(cx)
            || self.browser.instruments.busy()
            || !self.browser.instruments.adding()
        {
            return;
        }
        let Some(channel) = self
            .session
            .channel(track)
            .filter(|channel| channel.is_instrument())
        else {
            return;
        };
        let device = channel.instrument_device();
        if presets && !device.is_some_and(|device| self.has_factory_presets(device)) {
            return;
        }
        let origin = self.session.origin();
        let side = self.panels.side;
        let tab = self.browser.active;
        let layout = self.layout(window);
        let dock = self
            .panels
            .dock
            .filter(|_| layout.show_dock && !layout.show_arrange);
        let arrange = layout.show_arrange && !layout.show_side;
        let serial = self.browser.instruments.next_serial();
        self.browser.instruments.opening = Some(serial);
        let opened = move |app: &mut Self, result, window: &mut Window, cx: &mut Context<Self>| {
            if app.browser.instruments.opening != Some(serial) {
                return;
            }
            app.browser.instruments.opening = None;
            if let Err(error) = result {
                app.show_plugin_error(error, cx);
                return;
            }
            if !app.instrument_mutation_allowed(cx)
                || app.session.origin() != origin
                || app.panels.side != side
                || app.browser.active != tab
                || !app.session.channel(track).is_some_and(|channel| {
                    channel.is_instrument() && channel.instrument_device() == device
                })
            {
                cx.notify();
                return;
            }
            let target = Target {
                track,
                device,
                stamp: app.instrument_stamp(),
                focus,
                side,
                tab,
                dock,
                arrange,
            };
            // Change the tab before installing the mode, so navigation cleanup cannot cancel it.
            app.set_browser_tab(BrowserTab::Instruments, window, cx);
            let state = &mut app.browser.instruments;
            state.mode = if presets {
                Mode::Presets(target)
            } else {
                Mode::Replace(target)
            };
            state.clear_presets();
            if presets {
                state.scan = None;
                state.preset_scroll = UniformListScrollHandle::new();
            }
            state.focus_choice(window, cx);
            if let (true, Some(device)) = (presets, device) {
                app.prepare_instrument(InstrumentIntent::ListPresets(track, device), window, cx);
            }
            cx.notify();
        };
        if let Some(device) = device {
            self.after_plugin_close(device, window, cx, opened);
        } else {
            self.after_plugin_flush(window, cx, opened);
        }
    }

    pub(crate) fn cancel_instrument_choice(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.browser.instruments.mode.target().is_some() {
            self.finish_instrument_choice(window, cx);
            true
        } else {
            let state = &mut self.browser.instruments;
            let cancelled = state.opening.take().is_some() | state.preparation.take().is_some();
            if cancelled {
                cx.notify();
            }
            cancelled
        }
    }

    fn finish_instrument_choice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = &mut self.browser.instruments;
        let mode = std::mem::take(&mut state.mode);
        state.preparation = None;
        state.clear_presets();
        if let Mode::Replace(target) | Mode::Presets(target) = mode {
            self.browser.active = target.tab;
            if target.tab != BrowserTab::Home {
                self.browser.input = self.browser.tabs[target.tab as usize].input.clone();
            }
            self.side(target.side, window, cx);
            if target.arrange
                || target
                    .dock
                    .is_some_and(|dock| self.panels.dock == Some(dock))
            {
                if let Some(dock) = target.dock {
                    self.panels.set_dock(Some(dock));
                } else {
                    self.panels.arrange();
                }
                self.refresh_browser_scope(window, cx);
                self.focus.focus(window, cx);
                self.resize_timeline(window);
                self.refresh_waveforms(window);
            }
            // In the single-pane layout the header is mounted again on the next draw.
            if target.focus.is_rendered(window)
                || self.layout(window).show_arrange
                    && self.owns_header_actions(target.track, &target.focus)
            {
                target.focus.focus(window, cx);
            } else {
                self.focus_timeline_channel(target.track, window, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn apply_instrument(
        &mut self,
        key: Option<PluginKey>,
        at: Option<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.instruments_shown(window)
            || !self.instrument_mutation_allowed(cx)
            || self.browser.instruments.busy()
            || !self.browser.catalogue.instrument_visible(key.as_ref())
            || key
                .as_ref()
                .is_some_and(|key| self.browser.instruments.blocked(key))
        {
            return;
        }
        let intent = match &self.browser.instruments.mode {
            Mode::Add => {
                let Some(key) = key else {
                    self.add_instrument_track(at, window, cx);
                    return;
                };
                let clip = match self.initial_instrument_clip(at, cx) {
                    Ok(clip) => clip,
                    Err(error) => {
                        self.error = Some(
                            messages::notice!(messages::clip_edit::edit_error, captured_error = error => ref),
                        );
                        cx.notify();
                        return;
                    }
                };
                self.browser.tabs[BrowserTab::Instruments as usize].selected =
                    Some(plugin_id(&key));
                InstrumentIntent::Add(key, clip)
            }
            Mode::Replace(target) if at.is_none() => InstrumentIntent::Replace(target.track, key),
            _ => return,
        };
        self.prepare_instrument(intent, window, cx);
    }

    pub(crate) fn drop_instrument(
        &mut self,
        drag: &InstrumentDrag,
        beat: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if drag.stamp == self.instrument_stamp()
            && self.browser.instruments.can_drag(drag.key.as_ref())
        {
            self.apply_instrument(drag.key.clone(), Some(beat), window, cx);
        }
    }

    fn valid_instrument_intent(&self, intent: &InstrumentIntent) -> bool {
        let state = &self.browser.instruments;
        match (intent, &state.mode) {
            (InstrumentIntent::Add(key, _), Mode::Add) => {
                state.entry(key).is_some() && !state.blocked(key)
            }
            (InstrumentIntent::Replace(track, key), Mode::Replace(target)) => {
                target.track == *track
                    && self.target_matches(target)
                    && key
                        .as_ref()
                        .is_none_or(|key| state.entry(key).is_some() && !state.blocked(key))
            }
            (
                InstrumentIntent::ListPresets(track, device)
                | InstrumentIntent::ApplyPreset(track, device, _),
                Mode::Presets(target),
            ) => {
                target.track == *track
                    && target.device == Some(*device)
                    && self.target_matches(target)
                    && self
                        .session
                        .plugin_state(*device)
                        .is_some_and(|unit| !state.blocked(unit.key()))
                    && match intent {
                        InstrumentIntent::ApplyPreset(_, _, number) => {
                            state.preset_focus.contains_key(number)
                        }
                        _ => true,
                    }
            }
            _ => false,
        }
    }

    fn prepare_instrument(
        &mut self,
        intent: InstrumentIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.instruments_shown(window)
            || !self.instrument_mutation_allowed(cx)
            || self.browser.instruments.busy()
            || !self.valid_instrument_intent(&intent)
        {
            return;
        }
        let state = &self.browser.instruments;
        let (key, name, bytes, action) = match &intent {
            &InstrumentIntent::Replace(track, None) => {
                self.commit_instrument_routing(
                    RoutingOp::SetInstrument {
                        channel: track,
                        unit: None,
                    },
                    window,
                    cx,
                );
                return;
            }
            InstrumentIntent::Add(key, _) | InstrumentIntent::Replace(_, Some(key)) => {
                let Some(entry) = state.entry(key) else {
                    return;
                };
                (
                    key.clone(),
                    SharedString::from(&entry.name),
                    Arc::from([]),
                    HostAction::Capture,
                )
            }
            &InstrumentIntent::ListPresets(_, device)
            | &InstrumentIntent::ApplyPreset(_, device, _) => {
                let Some(unit) = self.session.plugin_state(device) else {
                    return;
                };
                let (action, name) =
                    if let InstrumentIntent::ApplyPreset(_, _, number) = intent {
                        let Some(preset) = state.presets.as_ref().and_then(|presets| {
                            presets.iter().find(|preset| preset.number == number)
                        }) else {
                            return;
                        };
                        (HostAction::Select(number), preset.name.as_str())
                    } else {
                        (HostAction::List, unit.name())
                    };
                (
                    unit.key().clone(),
                    SharedString::from(name),
                    unit.state().clone(),
                    action,
                )
            }
        };
        if !plugin::supported(&key) {
            return;
        }
        let stamp = self.instrument_stamp();
        let serial = self.browser.instruments.next_serial();
        let (rate, frames) = self
            .audio
            .as_ref()
            .map_or((48_000, 512), |audio| audio.plugin_probe_format());
        let config = ChainConfig::new(rate, frames, false);
        let stage = intent.stage();
        let cancel = plugin::Cancellation::default();
        let request = cancel.clone();
        let prepared_key = key.clone();
        let work = cx
            .background_spawn(async move { action.prepare(prepared_key, bytes, config, &request) });
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            view.update_in(cx, |app, window, cx| {
                if !app
                    .browser
                    .instruments
                    .preparation
                    .as_ref()
                    .is_some_and(|pending| pending.request.serial == serial)
                {
                    return;
                }
                let Some(pending) = app.browser.instruments.preparation.take() else {
                    return;
                };
                if app.instrument_stamp() != stamp
                    || !app.instruments_shown(window)
                    || !app.instrument_mutation_allowed(cx)
                    || !app.valid_instrument_intent(&intent)
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(prepared) => {
                        app.browser.instruments.failures.remove(&key);
                        app.accept_instrument(intent, key, &pending.name, prepared, window, cx);
                    }
                    Err(error) => {
                        app.browser.instruments.failures.insert(
                            key,
                            Failure {
                                kind: EffectFailureKind::from(&error),
                                reason: Notice::detail(intent.error(), error),
                                skipped: false,
                                retry: Some((stamp, intent)),
                            },
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.browser.instruments.preparation = Some(Preparation {
            stamp,
            name,
            stage,
            request: PluginRequest {
                serial,
                cancel,
                _task: task,
            },
        });
        cx.notify();
    }

    fn accept_instrument(
        &mut self,
        intent: InstrumentIntent,
        key: PluginKey,
        name: &str,
        result: Prepared,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let document = |state| PluginState::new(key, name, state);
        match (intent, result) {
            (InstrumentIntent::Add(_, clip), Prepared::State(state)) => {
                let edit = MidiEdit::new_plugin_track(&self.session, document(state), clip);
                self.create_midi_edit(edit, window, cx);
            }
            (InstrumentIntent::Replace(channel, Some(_)), Prepared::State(state)) => {
                self.commit_instrument_routing(
                    RoutingOp::SetInstrument {
                        channel,
                        unit: Some(document(state)),
                    },
                    window,
                    cx,
                );
            }
            (InstrumentIntent::ApplyPreset(channel, device, _), Prepared::State(state)) => {
                self.commit_instrument_routing(
                    RoutingOp::State {
                        channel,
                        device,
                        state,
                        own: Arc::default(),
                        version: None,
                    },
                    window,
                    cx,
                );
            }
            (InstrumentIntent::ListPresets(..), Prepared::Presets(presets)) => {
                let state = &mut self.browser.instruments;
                state.preset_focus = presets
                    .iter()
                    .map(|preset| (preset.number, cx.focus_handle().tab_stop(true)))
                    .collect();
                state.presets = Some(presets);
            }
            _ => unreachable!("instrument host result must match the requested operation"),
        }
    }

    fn commit_instrument_routing(
        &mut self,
        op: RoutingOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browser.instruments.committing = true;
        self.routing_edit(op, window, cx);
        self.browser.instruments.committing = false;
        if self.error.is_none() {
            self.finish_instrument_choice(window, cx);
        }
    }

    fn submit_preset(&mut self, number: i64, window: &mut Window, cx: &mut Context<Self>) {
        if let Mode::Presets(target) = &self.browser.instruments.mode
            && let Some(device) = target.device
        {
            self.prepare_instrument(
                InstrumentIntent::ApplyPreset(target.track, device, number),
                window,
                cx,
            );
        }
    }

    fn move_preset_selection(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.browser.instruments;
        if !state.presets() || state.busy() || event.keystroke.modifiers.modified() {
            return;
        }
        let Some(presets) = &state.presets else {
            return;
        };
        let Some(last) = presets.len().checked_sub(1) else {
            return;
        };
        let current = state
            .preset_selected
            .and_then(|number| presets.iter().position(|preset| preset.number == number));
        let ix = match event.keystroke.key.as_str() {
            "up" => current.map_or(last, |ix| ix.saturating_sub(1)),
            "down" => current.map_or(0, |ix| (ix + 1).min(last)),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        let number = presets[ix].number;
        state.preset_selected = Some(number);
        state
            .preset_scroll
            .scroll_to_item(ix, ScrollStrategy::Nearest);
        state.preset_focus[&number].focus(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn retry_instrument(&mut self, key: PluginKey, window: &mut Window, cx: &mut Context<Self>) {
        if !self.instrument_mutation_allowed(cx) || self.browser.instruments.busy() {
            return;
        }
        let retry = self
            .browser
            .instruments
            .failures
            .remove(&key)
            .and_then(|failure| failure.retry);
        if let Some((stamp, intent)) = retry
            && stamp == self.instrument_stamp()
            && self.valid_instrument_intent(&intent)
        {
            if let InstrumentIntent::ApplyPreset(_, _, number) = intent {
                self.browser.instruments.preset_selected = Some(number);
            }
            self.prepare_instrument(intent, window, cx);
            return;
        }
        let state = &self.browser.instruments;
        if let Mode::Presets(target) = &state.mode {
            if let Some(device) = target.device {
                let intent = state.preset_selected.map_or(
                    InstrumentIntent::ListPresets(target.track, device),
                    |number| InstrumentIntent::ApplyPreset(target.track, device, number),
                );
                self.prepare_instrument(intent, window, cx);
            }
        } else {
            self.apply_instrument(Some(key), None, window, cx);
        }
        cx.notify();
    }

    fn instrument_button(id: &'static str, copy: Message, cx: &App) -> Button {
        button(id, copy.text(cx)).small().h_6().tab_stop(true)
    }

    fn instrument_cancel_button(&self, cx: &Context<Self>) -> Button {
        Self::instrument_button("browser-cancel-instrument", copy::CANCEL_INSTRUMENT, cx)
            .track_focus(&self.browser.instruments.cancel_focus)
            .on_click(cx.listener(|app, _, window, cx| {
                app.cancel_instrument_choice(window, cx);
            }))
    }

    fn instrument_failure(&self, key: &PluginKey, cx: &Context<Self>) -> Option<Div> {
        let state = &self.browser.instruments;
        let failure = state.failures.get(key)?;
        let retry_key = key.clone();
        let skip_key = key.clone();
        let busy = state.busy() || !self.instrument_mutation_allowed(cx);
        Some(
            column()
                .gap_1()
                .child(div().child(failure.label().text(cx)))
                .child(
                    div()
                        .text_color(palette(cx).secondary)
                        .child(failure.reason.render(cx)),
                )
                .when(
                    failure.kind == EffectFailureKind::Authorization && !failure.skipped,
                    |panel| panel.child(div().child(copy::AUTHORIZE_INSTRUMENT.text(cx))),
                )
                .child(
                    row()
                        .gap_1()
                        .flex_wrap()
                        .child(
                            Self::instrument_button(
                                "browser-retry-instrument",
                                mixer_copy::RETRY,
                                cx,
                            )
                            .disabled(busy)
                            .on_click(cx.listener(
                                move |app, _, window, cx| {
                                    app.retry_instrument(retry_key.clone(), window, cx)
                                },
                            )),
                        )
                        .when(!failure.skipped, |actions| {
                            actions.child(
                                Self::instrument_button(
                                    "browser-skip-instrument",
                                    mixer_copy::SKIP,
                                    cx,
                                )
                                .disabled(busy)
                                .on_click(cx.listener(
                                    move |app, _, _, cx| {
                                        if let Some(failure) =
                                            app.browser.instruments.failures.get_mut(&skip_key)
                                        {
                                            failure.skipped = true;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        }),
                ),
        )
    }

    fn instrument_work_status(&self, cx: &App) -> Option<SharedString> {
        let state = &self.browser.instruments;
        if let Some(pending) = &state.preparation {
            Some(messages::mixer::panel_title(&pending.name, pending.stage.text(cx)).into())
        } else {
            self.instrument_unavailable()
                .map(|message| message.text(cx).into())
        }
    }

    pub(super) fn instrument_detail(
        &self,
        selection: Option<Option<&PluginKey>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &self.browser.instruments;
        let key = selection.flatten();
        let entry = key.and_then(|key| state.entry(key));
        let title: SharedString = match (entry, selection) {
            (Some(entry), _) => (&entry.name).into(),
            (None, Some(None)) => PIANO_NAME.into(),
            _ => copy::INSTRUMENTS.text(cx).into(),
        };
        let metadata: Option<SharedString> = match (entry, selection) {
            (Some(entry), _) => Some(match &entry.key {
                PluginKey::AudioUnit { version, .. } => {
                    copy::instrument_version(Locale::get(cx), &entry.maker, *version).into()
                }
                PluginKey::Clap { version, .. } | PluginKey::Vst3 { version, .. } => {
                    [entry.maker.as_str(), version.as_ref()]
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ")
                        .into()
                }
                PluginKey::BuiltIn(_) => (&entry.maker).into(),
            }),
            (None, Some(None)) => Some(copy::BUILT_IN.text(cx).into()),
            _ => None,
        };
        let target = state
            .mode
            .target()
            .and_then(|target| self.session.channel(target.track));
        let (id, action) = if target.is_some() {
            ("browser-replace-instrument", copy::REPLACE_INSTRUMENT)
        } else {
            ("browser-add-instrument", messages::editor::ADD_INSTRUMENT)
        };
        let allowed = selection.is_some()
            && !state.busy()
            && self.instrument_mutation_allowed(cx)
            && key.is_none_or(|key| entry.is_some() && !state.blocked(key));
        let failure = key.and_then(|key| self.instrument_failure(key, cx));
        let choice = selection.map(Option::<&_>::cloned);
        let scan_status: Option<SharedString> = if state.scan.is_some() {
            Some(copy::SCANNING_INSTRUMENTS.text(cx).into())
        } else if let Some(error) = &state.scan_error {
            Some(error.render(cx))
        } else if state.scanned && state.entries.is_empty() {
            Some(copy::NO_AU_INSTRUMENTS.text(cx).into())
        } else {
            None
        };
        browser_detail("browser-instrument-detail", BROWSER_INFO_HEIGHT, cx)
            .when_some(target, |panel, channel| {
                panel.child(div().child(copy::replace_instrument_target(
                    Locale::get(cx),
                    channel.name(),
                    channel.instrument().unwrap_or(PIANO_NAME),
                )))
            })
            .child(browser_info(StudioIcon::Instruments, title, metadata, cx))
            .when(target.is_some() && selection.is_none(), |panel| {
                panel.child(div().child(copy::PICK_REPLACEMENT.text(cx)))
            })
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Self::instrument_button(id, action, cx)
                            .when(target.is_some(), Button::primary)
                            .disabled(!allowed)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if let Some(key) = choice.clone() {
                                    app.apply_instrument(key, None, window, cx);
                                }
                            })),
                    )
                    .when(target.is_some() || state.preparation.is_some(), |actions| {
                        actions.child(self.instrument_cancel_button(cx))
                    })
                    .child(
                        Self::instrument_button(
                            "browser-rescan-instruments",
                            copy::RESCAN_INSTRUMENTS,
                            cx,
                        )
                        .disabled(state.scan.is_some())
                        .on_click(
                            cx.listener(|app, _, window, cx| app.rescan_instruments(window, cx)),
                        ),
                    ),
            )
            .when_some(self.instrument_work_status(cx), |panel, status| {
                panel.child(div().child(status))
            })
            .when_some(failure, |panel, failure| panel.child(failure))
            .when_some(scan_status, |panel, status| {
                panel.child(div().text_color(palette(cx).secondary).child(status))
            })
            .into_any_element()
    }

    pub(super) fn instrument_problems(&self, cx: &Context<Self>) -> Option<Div> {
        let state = &self.browser.instruments;
        Self::plugin_problems(
            "instruments-problems",
            &state.problems,
            state.scan.is_some(),
            Self::rescan_instruments,
            cx,
        )
    }

    /// CLAP and VST3 plug-ins offer their presets only in their own window.
    pub(crate) fn has_factory_presets(&self, device: DeviceId) -> bool {
        self.session.plugin_state(device).is_some_and(|unit| {
            matches!(unit.key(), PluginKey::AudioUnit { .. }) && plugin::supported(unit.key())
        })
    }

    pub(super) fn preset_panel(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.browser.instruments;
        let Mode::Presets(target) = &state.mode else {
            unreachable!("preset panel requires preset mode")
        };
        let channel = self.session.channel(target.track);
        let title = channel.map_or_else(
            || copy::INSTRUMENTS.text(cx).into(),
            |channel| {
                copy::factory_preset_target(
                    Locale::get(cx),
                    channel.name(),
                    channel.instrument().unwrap_or(PIANO_NAME),
                )
            },
        );
        let key = target
            .device
            .and_then(|device| self.session.plugin_state(device))
            .map(|unit| unit.key().clone());
        let weak = cx.weak_entity();
        let count = state.presets.as_ref().map_or(0, Vec::len);
        let list = uniform_list("browser-factory-presets", count, move |range, _, cx| {
            let Some(view) = weak.upgrade() else {
                return Vec::new();
            };
            let app = view.read(cx);
            let state = &app.browser.instruments;
            let Some(presets) = &state.presets else {
                return Vec::new();
            };
            range
                .filter_map(|ix| presets.get(ix))
                .map(|preset| {
                    let number = preset.number;
                    let focus = &state.preset_focus[&number];
                    let name = SharedString::from(&preset.name);
                    let number_label = format!("#{number}");
                    let accessible = SharedString::from(format!("{name} · {number_label}"));
                    let weak = weak.clone();
                    browser_row(
                        SharedString::from(format!("browser-preset-{number}")),
                        state.preset_selected == Some(number),
                        cx,
                    )
                    .track_focus(focus)
                    .disabled(state.busy())
                    .tooltip(accessible.clone())
                    .accessibility_label(accessible)
                    .child(
                        row()
                            .w_full()
                            .gap_2()
                            .child(div().flex_1().min_w_0().truncate().text_left().child(name))
                            .child(
                                div()
                                    .flex_none()
                                    .text_right()
                                    .text_color(palette(cx).secondary)
                                    .child(number_label),
                            ),
                    )
                    .on_click(move |event, window, cx| {
                        weak.update(cx, |app, cx| {
                            let state = &mut app.browser.instruments;
                            if !state.presets()
                                || state.busy()
                                || !state.preset_focus.contains_key(&number)
                            {
                                return;
                            }
                            state.preset_selected = Some(number);
                            if matches!(event, ClickEvent::Keyboard(_)) {
                                app.submit_preset(number, window, cx);
                            }
                            cx.notify();
                        })
                        .ok();
                    })
                })
                .collect()
        })
        .size_full()
        .track_scroll(&state.preset_scroll);
        let scroll = state.preset_scroll.0.borrow().base_handle.clone();
        let allowed = !state.busy()
            && self.instrument_mutation_allowed(cx)
            && key.as_ref().is_some_and(|key| !state.blocked(key));
        column()
            .flex_1()
            .min_h_0()
            .child(
                column()
                    .flex_none()
                    .px(unit(BROWSER_INSET))
                    .py_2()
                    .gap_1()
                    .child(div().child(title))
                    .child(
                        row()
                            .gap_1()
                            .flex_wrap()
                            .child(
                                Self::instrument_button(
                                    "browser-apply-preset",
                                    copy::APPLY_PRESET,
                                    cx,
                                )
                                .primary()
                                .disabled(!allowed || state.preset_selected.is_none())
                                .on_click(cx.listener(
                                    |app, _, window, cx| {
                                        if let Some(number) =
                                            app.browser.instruments.preset_selected
                                        {
                                            app.submit_preset(number, window, cx);
                                        }
                                    },
                                )),
                            )
                            .child(self.instrument_cancel_button(cx)),
                    )
                    .when_some(self.instrument_work_status(cx), |panel, status| {
                        panel.child(div().child(status))
                    })
                    .when_some(
                        key.as_ref()
                            .and_then(|key| self.instrument_failure(key, cx)),
                        |panel, failure| panel.child(failure),
                    )
                    .when(state.presets.as_ref().is_some_and(Vec::is_empty), |panel| {
                        let label = copy::NO_FACTORY_PRESETS.text(cx);
                        panel.child(
                            div()
                                .id("browser-no-factory-presets")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(label)
                                .text_color(palette(cx).secondary)
                                .child(label),
                        )
                    }),
            )
            .child(
                column()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(palette(cx).browser_tree)
                    .id("browser-preset-list")
                    .role(Role::ListBox)
                    .aria_label(copy::FACTORY_PRESETS.text(cx))
                    .test_support()
                    .on_key_down(cx.listener(Self::move_preset_selection))
                    .child(list)
                    .vertical_scrollbar(&scroll),
            )
    }
}
