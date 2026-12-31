use crate::{
    SessionMode,
    adjustment::Adjustments,
    analysis::AnalysisState,
    app_assets::StudioIcon,
    assistant::AssistantState,
    browser::{BrowserState, ShowFiles},
    clip_edit::ClipEditing,
    comparison::Comparison,
    document::{
        CancelExport, CollectMedia, DocumentState, ExportMidi, ExportStems, ExportWav,
        LocateMissingMedia, NewProject, Next, OpenProject, SaveProject, SaveProjectAs,
    },
    editor::{
        piano::{PianoState, ToggleKeyboardPerformance},
        takes::{ShowTakes, TakesState},
    },
    effects::OpenEffect,
    external::ExternalTools,
    import::{AddToTrack, ImportMidi, ImportState, ImportWav},
    layout::{
        Dock, GROUP_HEIGHT, GUTTER, Layout, PANEL_HEADER_HEIGHT, Panels, RULER_HEIGHT, SIDE_GUTTER,
        Side, Split, TITLE_HEIGHT, TOOLBAR_CONTROL_HEIGHT, TOOLBAR_GROUP_BOTTOM_INSET,
        TOOLBAR_GROUP_GAP, TOOLBAR_HEIGHT, TOOLBAR_ICON_BUTTON_WIDTH, TOOLBAR_MARGIN,
        TRANSPORT_HEIGHT,
    },
    live::{
        LiveState,
        workspace::{LIVE_SET, ShowLive},
    },
    messages as m,
    mixer::Mixer,
    output::{AudioWindow, OpenOutput},
    preferences::{ApplyPreferences, OpenPreferences, Preferences, SettingsWindow},
    recording::{
        AddAudioTrack, ApplyRecordingSetup, CancelRecordingSetup, RecordingSetup, RecordingState,
        StartRecording, ToggleClick,
    },
    theme::{self, Palette, TITLE, palette, unit},
    timeline::Timeline,
    transport::{LoopWholeSong, ReturnToZero, SetLoopEnd, SetLoopStart, ToggleLoop, Transport},
    waveforms::Waveforms,
};
use foil_project::{
    history::Edit as ProjectEdit,
    session::editing::Selection,
    session::{
        BRANCH, ChangeId, ChannelId, Clip, ClipId, Command, DeviceId, SONG, Session,
        print::PrintEdit, versions::BranchId,
    },
    time::{MIDI_PPQ, Time},
};
use gpui_kit::{
    component::{
        Disableable, Selectable, Sizable, TitleBar,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        input::{Input, InputState},
        menu::DropdownMenu,
        resizable::resize_handle,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use std::{collections::BTreeMap, ops::Range, path::PathBuf, rc::Rc, sync::Arc};

actions!(
    foil,
    [
        Arrange,
        Inspector,
        Overview,
        ToggleFollow,
        ChannelOverview,
        SingleChannel,
        Edit,
        Mix,
        Browser,
        Assistant,
        History,
        Analysis,
        Mastering,
        SwitchTheme,
        PlayPause,
        UndoEdit,
        RedoEdit,
        OpenDemo,
        AddInstrumentTrack,
        OpenExtensionCommands,
        Dismiss
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    crate::timeline::bind_keys(cx);
    crate::clip_edit::bind_keys(cx);
    crate::adjustment::bind_keys(cx);
    crate::analysis::bind_keys(cx);
    crate::mixer::bind_keys(cx);
    crate::comparison::bind_keys(cx);
    crate::assistant::bind_keys(cx);
    crate::import::bind_keys(cx);
    crate::browser::bind_keys(cx);
    crate::document::bind_keys(cx);
    crate::transport::bind_keys(cx);
    crate::preferences::bind_keys(cx);
    crate::extensions::palette::bind_keys(cx);
    crate::editor::takes::bind_keys(cx);
    crate::live::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("enter", ApplyRecordingSetup, Some("FoilRecordingSetup")),
        KeyBinding::new("escape", CancelRecordingSetup, Some("FoilRecordingSetup")),
        KeyBinding::new(
            "escape",
            CancelRecordingSetup,
            Some("FoilRecordingSetup > Input"),
        ),
        KeyBinding::new("r", StartRecording { keyboard: true }, Some("Foil")),
        KeyBinding::new("r", NoAction, Some("Input")),
        KeyBinding::new("i", NoAction, Some("Input")),
    ]);
    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    cx.bind_keys([
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-shift-p"
            } else {
                "ctrl-shift-p"
            },
            OpenExtensionCommands,
            Some("Foil"),
        ),
        KeyBinding::new("f2", Edit, Some("Foil")),
        KeyBinding::new("f3", Mix, Some("Foil")),
        KeyBinding::new("f4", Inspector, Some("Foil")),
        KeyBinding::new("f5", Browser, Some("Foil")),
        KeyBinding::new(undo, UndoEdit, Some("Foil")),
        KeyBinding::new(redo, RedoEdit, Some("Foil")),
        KeyBinding::new("space", PlayPause, Some("Foil")),
        KeyBinding::new("space", NoAction, Some("Input")),
        KeyBinding::new("escape", Dismiss, Some("Foil")),
        KeyBinding::new("escape", Dismiss, Some("FoilModal")),
        KeyBinding::new("escape", Dismiss, Some("FoilMixFilter > Input")),
        KeyBinding::new("escape", Dismiss, Some("FoilChangeFilter > Input")),
        KeyBinding::new("escape", Dismiss, Some("FoilGroupName > Input")),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("cmd-y", RedoEdit, Some("Foil"))]);
    }
}

pub(crate) fn row() -> Div {
    div().flex().items_center()
}
pub(crate) fn column() -> Div {
    div().flex().flex_col()
}
pub(crate) fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .compact()
        .h_6()
        .min_w_6()
        .px_1()
        .label(label)
}
pub(crate) fn toolbar_button(button: Button) -> Button {
    Styled::rounded(button, theme::TOOLBAR_CONTROL_RADIUS)
        .h(unit(TOOLBAR_CONTROL_HEIGHT))
        .px_1()
        .text_size(theme::BODY_SIZE)
}

pub(crate) fn toolbar_icon_button(
    id: &'static str,
    icon: StudioIcon,
    name: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let p = palette(cx);
    let name = name.into();
    toolbar_button(
        Button::new(id)
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(p.toolbar_icon)
                    .hover(p.hover)
                    .active(p.selected),
            )
            .xsmall(),
    )
    .w(unit(TOOLBAR_ICON_BUTTON_WIDTH))
    .child(icon.icon().size(theme::TOOLBAR_ICON_SIZE))
    .accessibility_label(name.clone())
    .tooltip(name)
}

pub(crate) fn text_input(input: &Entity<InputState>, cx: &App) -> Input {
    if m::Locale::get(cx) == m::Locale::En {
        return Input::new(input);
    }
    let state = input.downgrade();
    Input::new(input).context_menu(move |menu, _, cx| {
        use gpui_kit::base::input::{Copy, Cut, Paste, SelectAll};
        let Some(input) = state.upgrade() else {
            return menu;
        };
        let capabilities = input.read(cx).context_menu_capabilities();
        let editable = !capabilities.is_disabled() && !capabilities.is_readonly();
        menu.menu_with_disabled(
            m::CUT_TEXT.text(cx),
            !(editable && capabilities.is_copyable()),
            Box::new(Cut),
        )
        .menu_with_disabled(
            m::COPY_TEXT.text(cx),
            !capabilities.is_copyable(),
            Box::new(Copy),
        )
        .menu_with_disabled(m::PASTE_TEXT.text(cx), !editable, Box::new(Paste))
        .separator()
        .menu(m::SELECT_ALL_TEXT.text(cx), Box::new(SelectAll))
    })
}

struct EditLocation {
    channel: ChannelId,
    clips: BTreeMap<ChannelId, ClipId>,
    viewport: crate::timeline::Viewport,
    offset: Point<Pixels>,
    dock: Option<Dock>,
    beat: f64,
    focus: Option<FocusHandle>,
}

pub(crate) struct MusicLocation {
    song: BranchLocation,
    panels: Panels,
    piano: crate::editor::piano::PianoLocation,
    mixer_first: usize,
    focus: Option<FocusHandle>,
}

pub(crate) struct BranchLocation {
    automation: Option<crate::timeline::AutomationLocation>,
    selected: ChannelId,
    clips: BTreeMap<ChannelId, ClipId>,
    selection: Option<Selection>,
    primary: Option<ClipId>,
    viewport: crate::timeline::Viewport,
    lane_offset: Point<Pixels>,
    beat: f64,
    looping: bool,
    loop_region: Option<Range<Time>>,
}

enum AudioStructureChange {
    Clips,
    Arrangement,
    Routing,
    Replace,
}

struct EditBasis {
    structure: u64,
    selected_row: Option<usize>,
    undo: bool,
    import_clip_index: Option<usize>,
}

pub(crate) struct FoilApp {
    pub session: Session,
    pub mixer: Mixer,
    pub comparison: Comparison,
    pub(crate) analysis: AnalysisState,
    pub(crate) mastering: crate::mixer::mastering::MasteringState,
    pub(crate) listening: crate::listening::Listening,
    pub located: Option<ChangeId>,
    previous_location: Option<EditLocation>,
    branch_locations: BTreeMap<BranchId, BranchLocation>,
    pub adjustments: Adjustments,
    pub(crate) import: ImportState,
    pub(crate) clip_edit: Option<ClipEditing>,
    pub(crate) takes: TakesState,
    pub(crate) piano: PianoState,
    pub(crate) audio_view: crate::editor::AudioView,
    pub(crate) recording: RecordingState,
    _activation: Option<Subscription>,
    pub(crate) waveforms: Option<Waveforms>,
    pub(crate) document: DocumentState,
    _closed: Option<Subscription>,
    /// The main window. Commands from other windows run here.
    pub(crate) window: AnyWindowHandle,
    pub(crate) effect_windows: Vec<OpenEffect>,
    /// Devices whose effect window is being made.
    pub(crate) opening_effects: Vec<DeviceId>,
    _effect_closed: Subscription,
    demo_window: Option<Task<()>>,
    pub selected: ChannelId,
    pub last_clips: BTreeMap<ChannelId, ClipId>,
    pub panels: Panels,
    pub lanes: ScrollHandle,
    pub transport: Transport,
    pub(crate) audio: Option<AudioWindow>,
    pub clock: Option<Task<()>>,
    pub time: Timeline,
    _bounds: Subscription,
    _focus_lost: Subscription,
    pub(crate) settings: SettingsWindow,
    pub(crate) extensions: crate::extensions::ExtensionState,
    pub(crate) live: LiveState,
    pub(crate) assistant: AssistantState,
    pub(crate) external: ExternalTools,
    pub draft: Entity<InputState>,
    pub browser: BrowserState,
    pub focus: FocusHandle,
    pub error: Option<m::Notice>,
    pub previous_side: Option<Side>,
    /// The panel Studio Pro outlines in the gutter: the one last clicked or opened.
    pub(crate) active_panel: PanelRegion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PanelRegion {
    Inspector,
    Arrange,
    Dock,
    Side,
}
impl FoilApp {
    pub fn new(
        mode: SessionMode,
        lease: Option<Rc<()>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let demo = matches!(mode, SessionMode::Demo);
        let session = if demo {
            Session::demo()
        } else {
            Session::empty()
        };
        let mut panels = Panels::default();
        let closed = if demo {
            panels.inspector = true;
            panels.overview = Some(true);
            panels.set_side(Some(Side::Assistant));
            panels.set_dock(Some(Dock::Mix));
            panels.arrange();
            None
        } else {
            window.set_window_title(m::project::UNTITLED.text(cx));
            let view = cx.weak_entity();
            window.on_window_should_close(cx, move |window, cx| {
                view.update(cx, |app, cx| app.should_close(window, cx))
                    .unwrap_or(true)
            });
            let view = cx.weak_entity();
            let id = window.window_handle().window_id();
            Some(cx.on_window_closed(move |cx, closed| {
                if closed == id {
                    view.update(cx, |app, cx| {
                        app.import.cancel();
                        app.assistant_closed();
                        app.document.clear_request();
                        app.document.prompt = None;
                        app.waveforms = None;
                        app.release_audio(cx);
                        app.extensions = Default::default();
                    })
                    .ok();
                }
            }))
        };
        let view = cx.weak_entity();
        let effect_closed = cx.on_window_closed(move |cx, closed| {
            view.update(cx, |app, cx| app.window_closed(closed, cx))
                .ok();
        });
        let (width, height) = window_units(window);
        let initial = panels.layout(width, height);
        let wide = initial.wide_axis;
        let activation = (!demo).then(|| {
            cx.observe_window_activation(window, |app, w, cx| {
                if !w.is_window_active() {
                    app.cancel_clip_gesture(cx);
                    app.cancel_global_drag(cx);
                    app.cancel_piano_gesture(cx);
                    app.stop_piano_preview(cx);
                    app.cancel_loop_drag(cx);
                    if app.adjustments.fade_drag.take().is_some() {
                        cx.notify();
                    }
                    app.release_performance_notes(cx);
                    app.cancel_take_selection(cx);
                }
            })
        });
        let bounds = cx.observe_window_bounds(window, |app, w, cx| {
            app.cancel_clip_gesture(cx);
            app.cancel_piano_gesture(cx);
            app.cancel_loop_drag(cx);
            app.adjustments.fade_drag = None;
            app.resize_timeline(w);
            app.refresh_browser_scope(w, cx);
            app.refresh_waveforms(w);
            cx.notify();
        });
        let mut time = Timeline::new(wide, initial.timeline, demo, cx);
        time.connect(&session, window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // Virtual rows, clips, and transient controls can disappear between inputs.
        // Restore focus against the new tree so commands still reach Foil's context.
        let focus_lost = cx.on_focus_lost(window, |app, window, cx| {
            let root = if app.live.visible {
                &app.live.focus
            } else {
                &app.focus
            };
            window
                .focus_lost_restore_target(cx)
                .filter(|target| root.contains(target, window))
                .as_ref()
                .unwrap_or(root)
                .focus(window, cx);
        });
        let mut last_clips = BTreeMap::new();
        for clip in session.clips() {
            last_clips.entry(clip.channel()).or_insert(clip.id());
        }
        let audio = lease.map(|lease| {
            let install = |engine| AudioWindow::new(engine, lease, &session, window, cx);
            match mode {
                SessionMode::Audio => install(foil_audio::AudioEngine::new()),
                #[cfg(test)]
                SessionMode::ManualAudio(engine) => install(Ok(*engine)),
                #[cfg(test)]
                SessionMode::ManualAudioRecovery { initial, retry } => {
                    install(Err(initial)).with_retry_engine(*retry)
                }
                SessionMode::Demo => unreachable!("the demo never reserves audio output"),
            }
        });
        Self {
            audio,
            browser: BrowserState::new(&session, window, cx),
            adjustments: Adjustments::new(&session, window, cx),
            mixer: Mixer::new(window, cx),
            comparison: Comparison::new(window, cx),
            analysis: AnalysisState::new(cx),
            mastering: Default::default(),
            listening: Default::default(),
            assistant: AssistantState::new(&session, 0, window, cx),
            external: ExternalTools::new(cx),
            located: None,
            previous_location: None,
            branch_locations: BTreeMap::new(),
            import: ImportState::new(cx),
            clip_edit: (!demo).then(|| ClipEditing::new(window, cx)),
            takes: TakesState::new(window, cx),
            piano: PianoState::new(window, cx),
            audio_view: Default::default(),
            recording: RecordingState::new(cx),
            _activation: activation,
            waveforms: (!demo).then(|| Waveforms::new(window, cx)),
            document: DocumentState::new(cx),
            _closed: closed,
            window: window.window_handle(),
            effect_windows: Vec::new(),
            opening_effects: Vec::new(),
            _effect_closed: effect_closed,
            demo_window: None,
            session,
            selected: if demo {
                ChannelId::Vocal
            } else {
                ChannelId::Master
            },
            last_clips,
            panels,
            lanes: ScrollHandle::new(),
            transport: if demo {
                Transport::default()
            } else {
                Transport::audio()
            },
            clock: None,
            time,
            _bounds: bounds,
            _focus_lost: focus_lost,
            settings: SettingsWindow::new(window, cx),
            extensions: crate::extensions::ExtensionState::take(demo, cx),
            live: LiveState::new(window, cx),
            focus,
            error: None,
            previous_side: None,
            active_panel: PanelRegion::Arrange,
            draft: cx.new(|cx| InputState::new(window, cx).placeholder(m::DRAFT.text(cx))),
        }
    }
    pub(crate) fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.close_live_first(window, cx) {
            return false;
        }
        self.close_tempo_analysis(window, cx);
        if self.version_pending()
            || self.refuse_during_recording(cx)
            || self.refuse_during_export(cx)
            || self.refuse_during_print(cx)
        {
            return false;
        }
        self.cancel_clip_gesture(cx);
        self.cancel_replace(window, cx);
        if !self.session.dirty()
            && self.document.autosave.is_none()
            && !self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.has_plugin_editors())
        {
            self.import.cancel();
            self.assistant.close(window, cx);
            return true;
        }
        if self.document.prompt.is_none() && self.document.busy.is_none() {
            self.leave_live_to_close(window, cx);
            self.time.clear_drop_preview();
            self.request(Next::Close, window, cx);
        }
        false
    }

    pub(crate) fn replace_session(
        &mut self,
        session: Session,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_extension_palette(window, cx);
        self.extensions.grants.clear();
        self.clear_music_comparison(cx);
        self.end_extension_work(window, cx);
        self.extensions.status = None;
        self.extensions.retry = None;
        self.document.cancel_collection();
        self.stop_playback(cx);
        self.stop_listening(cx);
        self.reset_recording(cx);
        self.clear_song_gestures(window, cx);
        self.session = session;
        self.comparison = Comparison::new(window, cx);
        self.analysis.forget_reference(cx);
        self.mastering = Default::default();
        std::mem::take(&mut self.listening).release(cx);
        self.branch_locations.clear();
        self.assistant =
            AssistantState::new(&self.session, self.assistant.generation() + 1, window, cx);
        self.document.path = path;
        self.document.status = None;
        self.document.reset_transients();
        self.reset_song_view(None, window, cx);
        self.focus.focus(window, cx);
        self.sync_title(window, cx);
        if self.session.dirty() {
            self.schedule_autosave(window, cx);
        }
        cx.notify();
    }

    fn clear_song_gestures(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tempo_analysis(window, cx);
        self.cancel_global_form(window, cx);
        self.cancel_timing_form(window, cx);
        self.cancel_global_drag(cx);
        self.stop_piano_preview(cx);
        self.cancel_clip_gesture(cx);
        self.cancel_replace(window, cx);
        self.cancel_adjustment(window, cx);
    }

    pub(crate) fn branch_location(&self) -> BranchLocation {
        BranchLocation {
            automation: self.time.automation_location(),
            selected: self.selected,
            clips: self.last_clips.clone(),
            selection: self
                .clip_edit
                .as_ref()
                .and_then(|edit| edit.selection.clone()),
            primary: self.clip_edit.as_ref().and_then(|edit| edit.primary),
            viewport: self.time.viewport(),
            lane_offset: self.lanes.offset(),
            beat: self.transport.beat,
            looping: self.transport.looping,
            loop_region: self.loop_region(),
        }
    }

    pub(crate) fn switched_branch(
        &mut self,
        previous: BranchId,
        location: BranchLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Keep the document, chat and output engine (including the Panic latch).
        // Only the arrangement and its per-branch controls are now different.
        self.end_extension_work(window, cx);
        self.assistant.branch_changed();
        let bpm = self.session.tempo().initial_rate().bpm().round() as u16;
        self.assistant.sync_default_tempo(bpm, window, cx);
        self.stop_playback(cx);
        self.clear_music_comparison(cx);
        self.stop_listening(cx);
        self.reset_recording(cx);
        self.document.print = Default::default();
        self.clear_song_gestures(window, cx);
        self.branch_locations.insert(previous, location);
        let destination = self
            .branch_locations
            .remove(&self.session.versions().active_branch());
        self.reset_song_view(destination, window, cx);
        self.sync_title(window, cx);
    }

    pub(crate) fn restored_song(
        &mut self,
        old_structure: u64,
        selected_row: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old_beat = self.transport.beat;
        self.stop_playback(cx);
        // finish_edit converts the existing cursor from the previous tempo.
        self.transport.beat = old_beat;
        self.finish_edit(
            EditBasis {
                structure: old_structure,
                selected_row,
                undo: false,
                import_clip_index: None,
            },
            window,
            cx,
        );
    }

    fn reset_song_view(
        &mut self,
        location: Option<BranchLocation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mixer = Mixer::new(window, cx);
        self.analysis.reset();
        self.mastering = Default::default();
        self.located = None;
        self.previous_location = None;
        self.adjustments = Adjustments::new(&self.session, window, cx);
        self.import.reset();
        self.clip_edit = Some(ClipEditing::new(window, cx));
        self.piano = PianoState::new(window, cx);
        self.audio_view = Default::default();
        self.takes.reset();
        self.selected = self
            .session
            .channels()
            .iter()
            .map(|channel| channel.id())
            .find(|channel| channel.is_source())
            .unwrap_or(ChannelId::Master);
        self.last_clips.clear();
        self.lanes = ScrollHandle::new();
        self.transport = Transport::audio();
        let layout = self.layout(window);
        self.time = Timeline::new(layout.wide_axis, layout.timeline, false, cx);
        if let Some(location) = &location {
            self.time.restore(location.viewport);
            self.time
                .restore_automation(location.automation, &self.session);
            self.time.refresh_adaptive_grid(layout.timeline);
        }
        self.time.connect(&self.session, window, cx);
        self.browser.reconcile(&self.session);
        self.replace_browser_project(window, cx);
        if let Some(waveforms) = &mut self.waveforms {
            waveforms.reconcile(&self.session);
        }
        if let Some(audio) = &mut self.audio {
            audio.set_project(&self.session);
            audio.reset_transport();
        }
        self.error = None;
        let beat = if let Some(location) = location {
            if self.session.channel(location.selected).is_some() {
                self.selected = location.selected;
            }
            self.last_clips = location.clips;
            self.last_clips.retain(|channel, clip| {
                self.time
                    .clip(*clip)
                    .is_some_and(|c| c.channel() == *channel)
            });
            self.lanes.set_offset(location.lane_offset);
            self.transport
                .restore_loop(location.looping, location.loop_region);
            self.set_clip_selection(location.selection, location.primary, window, cx);
            location
                .beat
                .min(self.session.tempo().beat_at(self.session.end_time()))
        } else {
            self.set_clip_selection(None, None, window, cx);
            0.
        };
        for clip in self.session.clips() {
            self.last_clips.entry(clip.channel()).or_insert(clip.id());
        }
        self.sync_audio_status(cx);
        self.reconcile_audio_loop(cx);
        if beat != 0. {
            self.seek(beat, cx);
        }
        self.ensure_audio_clock(cx);
        self.sync_adjustments(window, cx);
        self.resize_timeline(window);
        self.refresh_waveforms(window);
        self.reconcile_effect_windows(cx);
    }

    fn open_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.demo_window.is_some() {
            return;
        }
        let open = crate::open_app(crate::arrange_options(cx), SessionMode::Demo, cx);
        self.demo_window = Some(cx.spawn_in(window, async move |view, cx| {
            let result = open.await;
            view.update(cx, |app, cx| {
                app.demo_window = None;
                if let Err(error) = result {
                    app.error = Some(m::notice!(m::import::window_error, error = error => detail));
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    pub fn layout(&self, window: &Window) -> Layout {
        let (width, height) = window_units(window);
        let mut layout = self.panels.layout(width, height);
        layout.globals = self.time.globals.height(layout.lane_area());
        layout
    }
    pub fn clip_id(&self) -> Option<ClipId> {
        self.selected_clip().map(|clip| clip.id())
    }

    pub(crate) fn selected_clip(&self) -> Option<&Arc<Clip>> {
        let id = match &self.clip_edit {
            Some(edit) => edit.primary?,
            None => *self.last_clips.get(&self.selected)?,
        };
        self.time
            .clip(id)
            .filter(|clip| clip.channel() == self.selected)
    }

    pub(crate) fn replacing(&self) -> bool {
        self.clip_edit
            .as_ref()
            .is_some_and(|edit| edit.pending.is_some())
    }

    pub(crate) fn clip_input_allowed(&self, window: &Window, cx: &App) -> bool {
        self.clip_pointer_allowed(window, cx) && !self.typing(window, cx)
    }

    pub(crate) fn clip_pointer_allowed(&self, window: &Window, cx: &App) -> bool {
        self.layout(window).show_arrange && self.music_pointer_allowed(cx)
    }

    pub(crate) fn music_pointer_allowed(&self, cx: &App) -> bool {
        self.clip_edit.is_some()
            && !self.time.globals.busy()
            && !self.timing_form_open()
            && !self.version_pending()
            && !self.version_dialog_open()
            && !self.parameter_picker_open()
            && !self.extension_modal()
            && !self.recording_busy()
            && !self.recording_modal()
            && !self.takes.link_open()
            && !self.replacing()
            && !self.adjustments.editing()
            && !self.settings.is_open()
            && !self.piano.form_open()
            && !self.composing(cx)
            && !self.adjustments.dragging()
            && !self.audio_modal()
            && !self.import.modal()
            && !self.document.modal()
            && !self.mixer.overlay_open()
            && !self.time.input_busy()
            && !cx.has_active_drag()
    }

    pub fn select_channel(&mut self, id: ChannelId, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.channel(id).is_none() {
            return;
        }
        if self.selected != id {
            self.stop_piano_preview(cx);
            self.release_performance_notes(cx);
            self.end_adjustment_drag(window, cx);
        }
        self.selected = id;
        self.mixer.master_selected = id == ChannelId::Master;
        self.sync_take_track();
        if self.clip_edit.is_some() {
            let primary = self
                .last_clips
                .get(&id)
                .copied()
                .filter(|clip| self.time.clip(*clip).is_some_and(|c| c.channel() == id))
                .or_else(|| self.time.first_clip(id));
            self.set_clip_selection(
                primary.map(|clip| Selection::Clips(vec![clip])),
                primary,
                window,
                cx,
            );
            return;
        }
        if !self.last_clips.contains_key(&id)
            && let Some(clip) = self.time.first_clip(id)
        {
            self.last_clips.insert(id, clip);
        }
    }
    pub fn select_clip(&mut self, id: ClipId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clip) = self.time.clip(id) else {
            return;
        };
        if self.clip_edit.is_some() {
            self.set_clip_selection(Some(Selection::Clips(vec![id])), Some(id), window, cx);
            return;
        }
        let channel = clip.channel();
        if self.last_clips.insert(channel, id) != Some(id) {
            self.end_adjustment_drag(window, cx);
        }
        self.select_channel(channel, window, cx);
    }
    pub fn execute(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        // What follows an edit uses the main window's layout and focus.
        if window.window_handle() != self.window {
            let main = self.window;
            let app = cx.entity();
            cx.defer(move |cx| {
                main.update(cx, |_, window, cx| {
                    app.update(cx, |app, cx| app.execute(command, window, cx))
                })
                .ok();
            });
            return;
        }
        if self.version_pending()
            || self.version_dialog_open()
            || self.refuse_during_recording(cx)
            || self.replacing()
            || self.live.visible
        {
            return;
        }
        if matches!(command, Command::Undo | Command::Redo) {
            self.after_plugin_flush(window, cx, move |app, result, window, cx| match result {
                Ok(()) => {
                    app.apply_project_command(command, window, cx);
                }
                Err(error) => app.show_plugin_error(error, cx),
            });
        } else {
            self.apply_project_command(command, window, cx);
        }
    }

    pub(crate) fn apply_plugin_state(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.version_pending() || self.replacing() || self.refuse_during_recording(cx) {
            return false;
        }
        self.apply_project_command(command, window, cx)
    }

    /// Whether `edit` is in the song now. `error` says why not.
    pub(crate) fn apply_print(
        &mut self,
        edit: PrintEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if window.window_handle() != self.window
            || self.version_pending()
            || self.version_dialog_open()
            || self.replacing()
            || self.refuse_during_recording(cx)
        {
            return false;
        }
        let revision = self.session.revision();
        self.apply_project_command(Command::Print(Box::new(edit)), window, cx)
            && self.session.revision() > revision
    }

    fn apply_project_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let undo = matches!(command, Command::Undo);
        let import = matches!(command, Command::Import(_));
        let relink = matches!(command, Command::RelinkMedia(_));
        let routing = matches!(command, Command::Routing(_));
        let inline_error = matches!(
            command,
            Command::AddAudioTrack
                | Command::Automation(_)
                | Command::EditClips(_)
                | Command::RecordPass(_)
                | Command::RecordCombined(..)
                | Command::Comp(_)
                | Command::SetTempo(_)
                | Command::Timing(_)
                | Command::Midi(_)
                | Command::Approve(_)
                | Command::Print(_)
        );
        let revision = self.session.revision();
        let basis = EditBasis {
            structure: self.session.structure_revision(),
            selected_row: self.time.track_index(self.selected),
            undo,
            import_clip_index: import.then(|| self.session.clips().len()),
        };
        let had_error = self.error.take().is_some();
        if let Err(error) = self.session.execute(command) {
            if routing {
                self.error =
                    Some(m::notice!(m::mixer::routing_error, routing_error = error => ref));
                cx.notify();
                return false;
            }
            if inline_error {
                self.error =
                    Some(m::notice!(m::clip_edit::edit_error, captured_error = error => ref));
                cx.notify();
                return false;
            }
            self.cancel_adjustment(window, cx);
            self.sync_audio_mix(None);
            self.sync_adjustments(window, cx);
            if import {
                self.import_failed(error);
            } else if relink {
                self.relink_error(
                    m::notice!(m::clip_edit::edit_error, captured_error = error => ref),
                );
            } else {
                self.error = Some(m::FAILED.into());
            }
            cx.notify();
            return false;
        }
        if revision == self.session.revision() {
            if !inline_error {
                self.sync_audio_mix(self.live_audio_adjustment());
            }
            if had_error {
                cx.notify();
            }
            return true;
        }

        self.finish_edit(basis, window, cx);
        self.schedule_autosave(window, cx);
        true
    }

    /// Only recording results may enter while ordinary project commands are blocked.
    pub(crate) fn apply_recording_passes(
        &mut self,
        passes: Vec<crate::recording::passes::Pass<'_>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), m::Notice> {
        let basis = EditBasis {
            structure: self.session.structure_revision(),
            selected_row: self.time.track_index(self.selected),
            undo: false,
            import_clip_index: None,
        };
        let total = passes.len();
        let result = passes.into_iter().enumerate().try_for_each(|(ix, pass)| {
            pass.execute(&mut self.session).map_err(|error| {
                m::Notice::formatted(move |locale| {
                    let cause = error
                        .downcast_ref::<foil_project::session::EditError>()
                        .map_or_else(
                            || format!("{error:#}"),
                            |error| m::clip_edit::edit_error(locale, error),
                        );
                    format!("{}\n{cause}", m::recording::pass_failure(locale, ix, total))
                })
            })
        });
        if basis.structure != self.session.structure_revision() {
            self.finish_edit(basis, window, cx);
        }
        result
    }

    fn finish_edit(&mut self, basis: EditBasis, window: &mut Window, cx: &mut Context<Self>) {
        self.time.globals.reconcile(&self.session);
        self.stop_piano_preview(cx);
        self.invalidate_music_comparison(cx);
        self.end_extension_work(window, cx);
        self.invalidate_listening(cx);
        self.cancel_clip_gesture(cx);
        self.cancel_piano_gesture(cx);
        self.close_piano_form(window, cx);
        self.takes.clear_selection();
        self.cancel_import_for_edit(window, cx);
        let history = self.session.history();
        let applied = if basis.undo {
            history.future().first()
        } else {
            history.past().last()
        };
        if matches!(applied, Some(ProjectEdit::Markers(_))) {
            self.time.refresh_markers(&self.session);
        } else if basis.structure != self.session.structure_revision() {
            let applied = applied.cloned();
            let midi = match &applied {
                Some(ProjectEdit::Midi(delta)) => Some(delta.as_ref()),
                Some(ProjectEdit::Approved(delta)) => delta.midi(),
                _ => None,
            };
            let tempo = midi.map(|delta| delta.tempo()).or_else(|| match &applied {
                Some(ProjectEdit::Tempo(delta)) => Some(delta.tempo()),
                Some(ProjectEdit::Restore(delta)) => Some(delta.tempo()),
                _ => None,
            });
            if let Some((before, after)) = tempo {
                let (old, new) = if basis.undo {
                    (after, before)
                } else {
                    (before, after)
                };
                if old != new {
                    let bpm = new.initial_rate().bpm().round() as u16;
                    self.assistant.sync_default_tempo(bpm, window, cx);
                    // When output is unavailable, the UI cursor still keeps its absolute time.
                    if let Ok(time) = old.time_at(self.transport.beat) {
                        self.transport.beat = new.beat_at(time);
                    }
                    self.disable_unfit_loop();
                }
            }
            let delta = match &applied {
                Some(ProjectEdit::Clips(delta)) => Some(delta.as_ref()),
                Some(
                    ProjectEdit::RecordPass(delta)
                    | ProjectEdit::RecordCombined(delta, _)
                    | ProjectEdit::Comp(delta),
                ) => delta.clips(),
                _ => None,
            };
            let audio_change = match &applied {
                Some(ProjectEdit::Tempo(delta)) if !delta.added().is_empty() => {
                    AudioStructureChange::Arrangement
                }
                Some(
                    ProjectEdit::Clips(_)
                    | ProjectEdit::RecordPass(_)
                    | ProjectEdit::RecordCombined(..)
                    | ProjectEdit::Comp(_)
                    | ProjectEdit::Tempo(_)
                    | ProjectEdit::AudioTiming(_)
                    | ProjectEdit::Value { .. },
                ) => AudioStructureChange::Clips,
                Some(ProjectEdit::Print(delta)) if delta.mutes_parts() => {
                    AudioStructureChange::Clips
                }
                Some(ProjectEdit::Automation(_)) => AudioStructureChange::Arrangement,
                Some(ProjectEdit::Routing(_)) => AudioStructureChange::Routing,
                // Of a mix only a new effect changes the structure.
                Some(ProjectEdit::Approved(delta)) if delta.midi().is_none() => {
                    AudioStructureChange::Routing
                }
                Some(ProjectEdit::Midi(_) | ProjectEdit::Approved(_)) => {
                    if midi.is_some_and(|delta| delta.channels().is_empty()) {
                        AudioStructureChange::Clips
                    } else {
                        AudioStructureChange::Arrangement
                    }
                }
                _ => AudioStructureChange::Replace,
            };
            let added_track = if basis.undo {
                None
            } else {
                match &applied {
                    Some(ProjectEdit::AddAudioTrack(channel)) => Some(channel.id()),
                    Some(ProjectEdit::Tempo(delta)) => {
                        delta.added().first().map(|&(track, _)| track)
                    }
                    _ => midi
                        .and_then(|delta| delta.channels().first())
                        .map(|channel| channel.id()),
                }
            };
            // A timing-only edit can be made at a ruler location past the last sound.
            let ruler_cursor = if matches!(&applied,Some(ProjectEdit::Tempo(delta)) if delta.added().is_empty())
                && !self.transport.playing
                && self.transport.beat > self.session.tempo().beat_at(self.session.end_time())
            {
                Some(self.transport.beat)
            } else {
                None
            };
            let lost_channel = self.structure_changed(basis.selected_row, audio_change, window, cx);
            if let Some(beat) = ruler_cursor {
                self.seek(beat, cx);
            }
            if let Some(clip) = basis
                .import_clip_index
                .and_then(|ix| self.session.clips().get(ix))
            {
                let id = clip.id();
                let channel = clip.channel();
                let beat = clip.beat_range(self.session.tempo()).start;
                let tempo = self.session.tempo();
                let pulse = (beat * MIDI_PPQ as f64).round() as u64;
                let bar = tempo.meter_at(pulse).bar_pulses() as f64 / MIDI_PPQ as f64;
                self.panels.arrange();
                self.select_clip(id, window, cx);
                self.time.locate(beat, beat + bar);
                self.seek(beat, cx);
                if self.adjustments.editing() || self.mixer.overlay_open() {
                    self.reveal_timeline_channel(channel, window);
                } else {
                    self.focus_timeline_channel(channel, window, cx);
                }
            } else if let Some(track) = added_track {
                self.select_channel(track, window, cx);
            } else if let Some(ProjectEdit::Print(delta)) = &applied
                && !delta.mutes_parts()
            {
                let clips = if basis.undo {
                    delta.inputs()
                } else {
                    delta.results()
                };
                self.select_printed_clips(clips, window, cx);
            } else if !matches!(applied, Some(ProjectEdit::Automation(_)))
                && !matches!(&applied, Some(ProjectEdit::Routing(delta))
                    if delta.action() == foil_project::session::routing::RoutingAction::SetInstrument)
            {
                self.reconcile_clip_selection(delta, basis.undo, lost_channel, window, cx);
            }
            self.sync_adjustments(window, cx);
            if !self.recording_busy() {
                self.refresh_waveforms(window);
            }
        } else {
            self.mix_changed(window, cx);
            self.refresh_instruments(window, cx);
        }
        self.reconcile_piano(cx);
        self.refresh_parameter_picker(window, cx);
        if self.document.modal() && self.missing_media_count() == 0 {
            self.close_missing_media(window, cx);
        }
        self.sync_title(window, cx);
        self.refresh_music_comparison(cx);
        cx.notify();
    }

    fn structure_changed(
        &mut self,
        old_selected_row: Option<usize>,
        audio_change: AudioStructureChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.time.clear_drop_preview();
        self.time.cancel_loop_drag();
        self.reconcile_recording_tracks();
        if matches!(audio_change, AudioStructureChange::Routing)
            || !matches!(audio_change, AudioStructureChange::Replace)
                && self.audio.as_ref().is_some_and(|audio| audio.project_ready)
        {
            self.normalize_audio_loop();
            let range = self.audio_loop();
            if let Some(audio) = &mut self.audio {
                if matches!(
                    audio_change,
                    AudioStructureChange::Arrangement | AudioStructureChange::Routing
                ) {
                    audio.apply_arrangement(&self.session, range);
                } else {
                    audio.apply_clip_edit(&self.session, range);
                }
            }
        } else {
            if let Some(audio) = &mut self.audio {
                audio.set_project(&self.session);
            }
            self.reconcile_audio_loop(cx);
        }
        self.sync_audio_status(cx);
        self.ensure_audio_clock(cx);
        let end = self.session.end_time();
        self.transport.beat = self.transport.beat.min(self.session.tempo().beat_at(end));
        self.time.connect(&self.session, window, cx);
        self.adjustments.reconcile(&self.session, window, cx);
        self.reconcile_adjustment(window, cx);
        self.reconcile_mixer(window, cx);
        self.refresh_channel_filter(cx);
        self.reconcile_audio_view();
        self.browser.reconcile(&self.session);
        self.revise_browser_project(window, cx);
        self.last_clips.retain(|channel, clip| {
            self.time
                .clip(*clip)
                .is_some_and(|c| c.channel() == *channel)
        });
        let lost_channel = self.session.channel(self.selected).is_none();
        if lost_channel {
            self.selected = self
                .time
                .track_near(old_selected_row.unwrap_or_default())
                .unwrap_or(ChannelId::Master);
        }
        self.reconcile_takes(window, cx);
        if let Some(waveforms) = &mut self.waveforms {
            waveforms.reconcile(&self.session);
        }
        self.reconcile_effect_windows(cx);
        lost_channel
    }

    fn mix_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_adjustments(window, cx);
        self.sync_audio_mix(self.live_audio_adjustment());
    }

    pub fn show_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_clip_gesture(cx);
        self.end_adjustment_drag(window, cx);
        let editable = self.edit_available();
        if editable && self.clip_id().is_none() {
            self.takes.set_shown(true);
        }
        self.panels.set_dock(Some(Dock::Edit));
        self.refresh_browser_scope(window, cx);
        if editable {
            self.piano.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        self.resize_timeline(window);
        self.refresh_waveforms(window);
        cx.notify();
    }
    pub(crate) fn typing(&self, w: &Window, cx: &App) -> bool {
        self.adjustments.editing()
            || self.time.globals.modal()
            || self.timing_form_open()
            || self.document.tempo.modal()
            || self.mixer.filter_typing(w, cx)
            || self.mixer.name_typing(w, cx)
            || self.change_filter_typing(w, cx)
            || [&self.browser.input, &self.draft]
                .iter()
                .any(|i| i.focus_handle(cx).is_focused(w))
            || self.assistant.typing(w, cx)
            || self.recording_typing(w, cx)
            || self.settings.typing(w, cx)
            || self.piano.form_open()
            || self.version_dialog_open()
            || self.parameter_picker_open()
            || self.extension_modal()
    }
    pub(crate) fn composing(&self, cx: &App) -> bool {
        self.adjustments.composing(cx)
            || self.time.globals.composing(cx)
            || self.timing_composing(cx)
            || self.mixer.filter_composing(cx)
            || self.mixer.name_composing(cx)
            || self.change_filter_composing(cx)
            || self.browser.input.read(cx).is_composing()
            || self.draft.read(cx).is_composing()
            || self.assistant.composing(cx)
            || self.recording_composing(cx)
            || self.settings.composing(cx)
            || self.piano.composing(cx)
            || self.version_composing(cx)
            || self.parameter_picker_composing(cx)
            || self.extension_palette_composing(cx)
    }
    pub(crate) fn navigate_history(
        &mut self,
        cmd: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.typing(w, cx) || self.composing(cx) || self.audio_modal() || self.replacing() {
            cx.propagate();
            return;
        }
        let history = self.session.history();
        if matches!(cmd, Command::Undo) && history.past().is_empty()
            || matches!(cmd, Command::Redo) && history.future().is_empty()
        {
            return;
        }
        self.cancel_adjustment(w, cx);
        self.execute(cmd, w, cx);
    }
    pub fn toggle_dock(&mut self, dock: Dock, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_dock(dock, false, window, cx);
    }

    fn switch_dock(
        &mut self,
        dock: Dock,
        single_channel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_clip_gesture(cx);
        self.cancel_piano_gesture(cx);
        self.stop_piano_preview(cx);
        self.takes.clear_selection();
        self.cancel_adjustment(window, cx);
        let same = self.panels.dock == Some(dock)
            && (dock == Dock::Edit || self.mixer.single_channel == single_channel);
        if same && self.layout(window).show_dock {
            self.panels.set_dock(None);
        } else if dock == Dock::Edit {
            self.active_panel = PanelRegion::Dock;
            self.show_edit(window, cx);
            return;
        } else {
            self.active_panel = PanelRegion::Dock;
            self.mixer.single_channel = single_channel;
            self.panels.set_dock(Some(dock));
        }
        self.refresh_browser_scope(window, cx);
        self.focus.focus(window, cx);
        self.resize_timeline(window);
        self.refresh_waveforms(window);
        cx.notify();
    }
    pub fn side(&mut self, side: Option<Side>, window: &mut Window, cx: &mut Context<Self>) {
        if side == Some(Side::History)
            && self
                .extensions
                .review
                .as_ref()
                .is_some_and(|review| self.extension_owns_comparison(review.call.request_id))
        {
            self.clear_music_comparison(cx);
        }
        self.cancel_clip_gesture(cx);
        self.cancel_adjustment(window, cx);
        if side == Some(Side::Browser) && self.panels.side != side {
            self.previous_side = self.panels.side;
        }
        self.panels.set_side(side);
        if side.is_some() {
            self.active_panel = PanelRegion::Side;
        }
        self.refresh_browser_scope(window, cx);
        if side == Some(Side::Assistant) {
            self.assistant_opened(cx);
        }
        if side == Some(Side::Browser) {
            self.browser.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        self.resize_timeline(window);
        self.refresh_waveforms(window);
        cx.notify();
    }
    fn browser_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let side = if self.panels.side == Some(Side::Browser) && self.layout(window).show_side {
            self.previous_side
        } else {
            Some(Side::Browser)
        };
        self.side(side, window, cx);
    }
    fn toggle_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_clip_gesture(cx);
        self.end_adjustment_drag(window, cx);
        let (width, height) = window_units(window);
        self.panels.toggle_inspector(width, height);
        self.refresh_browser_scope(window, cx);
        self.resize_timeline(window);
        self.refresh_waveforms(window);
        cx.notify();
    }

    fn toggle_overview(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.cancel_clip_gesture(cx);
        self.panels.overview = Some(self.layout(window).overview == 0.);
        self.refresh_waveforms(window);
        cx.notify();
    }

    pub(crate) fn follow_active(&self) -> bool {
        self.audio.as_ref().is_some_and(|audio| {
            if self.transport.playing {
                audio.follow
            } else {
                audio.follow_enabled
            }
        })
    }

    pub(crate) fn can_toggle_follow(&self, cx: &App) -> bool {
        self.music_pointer_allowed(cx) && !self.time.gesturing()
    }

    pub(crate) fn toggle_follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_toggle_follow(cx) {
            return;
        }
        let enabled = !self.follow_active();
        let Some(audio) = &mut self.audio else {
            return;
        };
        audio.follow_enabled = enabled;
        if self.transport.playing {
            audio.follow = enabled;
            if enabled && self.time.follow(self.transport.beat) {
                self.refresh_waveforms(window);
            }
        }
        cx.notify();
    }

    fn toolbar(&self, l: Layout, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let show_commands = !self.session.is_demo() && !self.extensions.safe_mode;
        let has_takes = self.has_selected_takes();
        let routed = self.channel_overview_open(l);
        let show_mixer = self.console_visible(l);
        let single_channel = self.single_channel_visible(l);
        let inspector = l.show_inspector;
        let edit = l.show_dock && self.panels.dock == Some(Dock::Edit);
        let browser = l.show_side && self.panels.side == Some(Side::Browser);
        let show_overview = l.overview > 0.;
        let follow = self
            .audio
            .as_ref()
            .map(|_| (self.follow_active(), self.can_toggle_follow(cx)));
        let history = self.session.history();
        let demo = self.session.is_demo();
        let import_enabled = self.allows_import();
        let add_enabled = import_enabled && self.selected.is_source();
        let output_enabled = self.allows_audio_output();
        let busy = self.recording_busy();
        let click = self.recording.click();
        let loop_enabled = !demo && !busy && self.play_end_beat() > 0.;
        let add_instrument = self.allows_midi_creation();
        let instrument = self.selected_instrument();
        let performance = self.keyboard_performance();
        let view = toolbar_icon_button("view", StudioIcon::Layout, m::VIEW.text(cx), cx)
            .w(unit(44.))
            .child(
                StudioIcon::Caret
                    .icon()
                    .size(unit(8.))
                    .text_color(p.toolbar_caret),
            )
            .track_focus(&self.settings.trigger)
            .dropdown_menu(move |mut menu, window, cx| {
                // The default cap is half the window, which hides later view commands.
                menu = menu.scrollable(true).max_h(
                    window.viewport_size().height
                        - unit(TITLE_HEIGHT + TOOLBAR_HEIGHT + GUTTER).to_pixels(window.rem_size()),
                );
                if !demo {
                    menu = menu
                        .menu_with_enable(
                            m::import::IMPORT_WAV.text(cx),
                            Box::new(ImportWav),
                            import_enabled,
                        )
                        .menu_with_enable(
                            m::import::ADD_TO_TRACK.text(cx),
                            Box::new(AddToTrack),
                            add_enabled,
                        )
                        .menu(m::import::OPEN_DEMO.text(cx), Box::new(OpenDemo))
                        .menu(LIVE_SET.text(cx), Box::new(ShowLive))
                        .separator()
                        .menu_with_enable(
                            m::recording::ADD_TRACK.text(cx),
                            Box::new(AddAudioTrack),
                            !busy,
                        )
                        .menu_with_enable(
                            m::recording::SETUP.text(cx),
                            Box::new(RecordingSetup),
                            !busy,
                        )
                        .map(|menu| {
                            if instrument {
                                menu.menu_with_check_and_disabled(
                                    m::recording::MIDI_PLAY_KEYS.text(cx),
                                    performance,
                                    Box::new(ToggleKeyboardPerformance),
                                    busy,
                                )
                            } else {
                                menu
                            }
                        })
                        .menu_with_enable(
                            m::transport::RECORD.text(cx),
                            Box::new(StartRecording { keyboard: false }),
                            !busy,
                        )
                        .menu_with_check_and_disabled(
                            m::transport::CLICK.text(cx),
                            click,
                            Box::new(ToggleClick),
                            busy,
                        )
                        .separator()
                        .menu_with_enable(
                            m::output::OPEN.text(cx),
                            Box::new(OpenOutput),
                            output_enabled,
                        )
                        .menu(
                            m::transport::RETURN_TO_START.text(cx),
                            Box::new(ReturnToZero),
                        )
                        .menu_with_enable(
                            m::transport::LOOP.text(cx),
                            Box::new(ToggleLoop),
                            loop_enabled,
                        )
                        .menu_with_enable(
                            m::transport::SET_LOOP_START.text(cx),
                            Box::new(SetLoopStart),
                            loop_enabled,
                        )
                        .menu_with_enable(
                            m::transport::SET_LOOP_END.text(cx),
                            Box::new(SetLoopEnd),
                            loop_enabled,
                        )
                        .menu_with_enable(
                            m::transport::LOOP_WHOLE.text(cx),
                            Box::new(LoopWholeSong),
                            loop_enabled,
                        )
                        .separator();
                }
                menu.menu(m::ARRANGE.text(cx), Box::new(Arrange))
                    .menu_with_check(m::INSPECTOR.text(cx), inspector, Box::new(Inspector))
                    .menu_with_check(m::OVERVIEW.text(cx), show_overview, Box::new(Overview))
                    .when_some(follow, |menu, (active, enabled)| {
                        menu.menu_with_check_and_disabled(
                            m::transport::FOLLOW.text(cx),
                            active,
                            Box::new(ToggleFollow),
                            !enabled,
                        )
                    })
                    .separator()
                    .menu_with_check(m::EDIT.text(cx), edit, Box::new(Edit))
                    .menu_with_enable(m::takes::SHOW.text(cx), Box::new(ShowTakes), has_takes)
                    .menu_with_check(
                        m::mixer::SINGLE_CHANNEL.text(cx),
                        single_channel,
                        Box::new(SingleChannel),
                    )
                    .menu_with_check(m::MIX.text(cx), show_mixer, Box::new(Mix))
                    .menu_with_check_and_disabled(
                        m::CHANNEL_OVERVIEW.text(cx),
                        routed,
                        Box::new(ChannelOverview),
                        !show_mixer || !l.routing_row_fits(),
                    )
                    .separator()
                    .menu_with_check(m::BROWSER.text(cx), browser, Box::new(Browser))
                    .menu(m::browser::FILES.text(cx), Box::new(ShowFiles))
                    .menu(m::ASSISTANT.text(cx), Box::new(Assistant))
                    .menu(m::HISTORY.text(cx), Box::new(History))
                    .when(!demo, |menu| {
                        menu.menu(m::ANALYSIS.text(cx), Box::new(Analysis))
                            .menu(m::mastering::MASTERING.text(cx), Box::new(Mastering))
                    })
                    .separator()
                    .menu(m::preferences::OPEN.text(cx), Box::new(OpenPreferences))
                    .when(show_commands, |menu| {
                        menu.menu(
                            m::extensions::palette::OPEN.text(cx),
                            Box::new(OpenExtensionCommands),
                        )
                    })
                    .menu(
                        if theme::dark(cx) {
                            m::LIGHT.text(cx)
                        } else {
                            m::DARK.text(cx)
                        },
                        Box::new(SwitchTheme),
                    )
                    .map(|menu| {
                        if demo {
                            menu
                        } else {
                            menu.separator().menu_with_enable(
                                m::editor::ADD_INSTRUMENT.text(cx),
                                Box::new(AddInstrumentTrack),
                                add_instrument,
                            )
                        }
                    })
            });
        let feedback = [
            self.import_feedback(cx),
            Preferences::problem_label(cx).map(|detail| {
                button("settings-attention", m::preferences::PROBLEM.text(cx))
                    .min_w_0()
                    .flex_shrink_1()
                    .tab_stop(true)
                    .tooltip(detail)
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.open_preferences(window.focused(cx), window, cx)
                    }))
                    .into_any_element()
            }),
            self.project_feedback(cx).map(IntoElement::into_any_element),
            self.waveforms
                .as_ref()
                .and_then(Waveforms::warning)
                .map(|warning| {
                    div()
                        .id("waveform-cache-warning")
                        .role(Role::Status)
                        .min_w_0()
                        .truncate()
                        .text_color(p.secondary)
                        .child(warning.render(cx))
                        .into_any_element()
                }),
            self.piano_preview_feedback()
                .or(self.error.as_ref())
                .map(|notice| notice.render(cx))
                .or_else(|| demo.then(|| m::VISUAL.text(cx).into()))
                .map(|status| {
                    div()
                        .id("arrange-status")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(status.clone())
                        .min_w_0()
                        .truncate()
                        .text_color(p.secondary)
                        .child(status)
                        .into_any_element()
                }),
        ];
        let has_feedback = feedback.iter().any(Option::is_some);
        row()
            .h(unit(TOOLBAR_HEIGHT))
            .flex_none()
            .items_end()
            .bg(p.panel)
            .px(unit(TOOLBAR_MARGIN))
            .pb(unit(TOOLBAR_GROUP_BOTTOM_INSET))
            .gap(unit(TOOLBAR_GROUP_GAP))
            .children(self.clip_toolbar(l, cx))
            .child(
                chrome_group(p)
                    .child(
                        toolbar_icon_button("undo", StudioIcon::Undo, m::UNDO.text(cx), cx)
                            .disabled(history.past().is_empty())
                            .when_some(history.past().last(), |b, e| {
                                b.tooltip(m::history::description(
                                    m::Locale::get(cx),
                                    &self.session,
                                    e,
                                ))
                            })
                            .on_click(
                                cx.listener(|app, _, w, cx| app.execute(Command::Undo, w, cx)),
                            ),
                    )
                    .child(
                        toolbar_icon_button("redo", StudioIcon::Redo, m::REDO.text(cx), cx)
                            .disabled(history.future().is_empty())
                            .when_some(history.future().first(), |b, e| {
                                b.tooltip(m::history::description(
                                    m::Locale::get(cx),
                                    &self.session,
                                    e,
                                ))
                            })
                            .on_click(
                                cx.listener(|app, _, w, cx| app.execute(Command::Redo, w, cx)),
                            ),
                    ),
            )
            .when(!demo, |bar| {
                bar.child(chrome_group(p).child(toolbar_button(self.import_button(
                    "import-wav",
                    m::import::IMPORT_WAV.text(cx),
                    false,
                ))))
            })
            .when(self.recording_report_available(), |bar| {
                bar.child(
                    chrome_group(p).child(
                        toolbar_button(button(
                            "recording-report",
                            m::recording::STOP_DETAILS.text(cx),
                        ))
                        .tab_stop(true)
                        .on_click(cx.listener(|app, _, w, cx| app.open_recording_report(w, cx))),
                    ),
                )
            })
            .when(l.inline_overview(), |bar| {
                bar.child(
                    chrome_group(p).child(
                        toolbar_icon_button(
                            "overview-toggle",
                            StudioIcon::Layout,
                            m::OVERVIEW.text(cx),
                            cx,
                        )
                        .selected(show_overview)
                        .when(show_overview, |b| {
                            b.bg(p.tool_selected).text_color(p.tool_selected_icon)
                        })
                        .on_click(cx.listener(|app, _, w, cx| app.toggle_overview(w, cx))),
                    ),
                )
            })
            // Feedback uses the remaining space, never the View and Project slots.
            .child(row().flex_1().min_w_0().when(has_feedback, |space| {
                space.child(
                    chrome_group(p)
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .justify_end()
                        .text_size(theme::BODY_SIZE)
                        .children(feedback.into_iter().flatten()),
                )
            }))
            .when(l.inline_audio_output() && !demo, |bar| {
                bar.children(
                    self.output_button(false, cx)
                        .map(|button| chrome_group(p).child(toolbar_button(button))),
                )
            })
            .child(chrome_group(p).child(view))
            .when(!demo, |bar| {
                let enabled = self.allows_document();
                let exporting = self.exporting();
                let export = self.allows_export();
                let import_midi = self.allows_import();
                let export_midi = self.allows_midi_export();
                let cancel_export = self.can_cancel_export();
                let replaceable = enabled && !exporting;
                let locate = enabled && self.missing_media_count() > 0;
                let collect = enabled && self.document.path.is_some();
                let project = toolbar_button(button("project-menu", m::project::MENU.text(cx)))
                    .dropdown_menu(move |menu, _, cx| {
                        menu.menu_with_enable(
                            m::project::NEW.text(cx),
                            Box::new(NewProject),
                            replaceable,
                        )
                        .menu_with_enable(
                            m::project::OPEN.text(cx),
                            Box::new(OpenProject),
                            replaceable,
                        )
                        .separator()
                        .menu_with_enable(
                            m::project::SAVE.text(cx),
                            Box::new(SaveProject),
                            enabled || busy,
                        )
                        .menu_with_enable(
                            m::project::SAVE_AS.text(cx),
                            Box::new(SaveProjectAs),
                            enabled,
                        )
                        .separator()
                        .menu_with_enable(
                            m::midi_file::IMPORT_MENU.text(cx),
                            Box::new(ImportMidi),
                            import_midi,
                        )
                        .menu_with_enable(
                            m::midi_file::EXPORT_MENU.text(cx),
                            Box::new(ExportMidi),
                            export_midi,
                        )
                        .map(|menu| {
                            if exporting {
                                menu.menu_with_enable(
                                    m::project::EXPORT_CANCEL.text(cx),
                                    Box::new(CancelExport),
                                    cancel_export,
                                )
                            } else {
                                menu.menu_with_enable(
                                    m::project::EXPORT.text(cx),
                                    Box::new(ExportWav),
                                    export,
                                )
                                .menu_with_enable(
                                    m::project::EXPORT_STEMS.text(cx),
                                    Box::new(ExportStems),
                                    export,
                                )
                            }
                        })
                        .separator()
                        .menu_with_enable(
                            m::project::LOCATE_MISSING.text(cx),
                            Box::new(LocateMissingMedia),
                            locate,
                        )
                        .menu_with_enable(
                            m::project::COLLECT.text(cx),
                            Box::new(CollectMedia),
                            collect,
                        )
                    });
                bar.child(chrome_group(p).child(project))
            })
    }
    pub(crate) fn save_music_location(&mut self, window: &Window, cx: &App) {
        if self.comparison.music_location.is_none() {
            self.comparison.music_location = Some(MusicLocation {
                song: self.branch_location(),
                panels: self.panels.clone(),
                piano: self.piano.location(),
                mixer_first: self.mixer.bank_start(),
                focus: window.focused(cx),
            });
        }
    }

    pub(crate) fn take_music_location(&mut self) -> Option<MusicLocation> {
        self.comparison.music_location.take()
    }

    pub(crate) fn clear_music_location(&mut self) {
        self.comparison.music_location = None;
    }

    pub(crate) fn restore_music_location(
        &mut self,
        prior: MusicLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        self.stop_piano_preview(cx);
        let song = prior.song;
        self.last_clips = song.clips;
        if self.session.channel(song.selected).is_some() {
            self.selected = song.selected;
        }
        self.set_clip_selection(song.selection, song.primary, window, cx);
        self.panels = prior.panels;
        self.mixer.set_bank_start(prior.mixer_first);
        self.piano.restore_location(prior.piano);
        self.reconcile_piano(cx);
        self.resize_timeline(window);
        self.time.restore(song.viewport);
        self.time.restore_automation(song.automation, &self.session);
        self.time
            .refresh_adaptive_grid(self.layout(window).timeline);
        self.lanes.set_offset(song.lane_offset);
        if !self.transport.playing && !self.recording_busy() && !self.recording_modal() {
            self.seek(song.beat, cx);
        }
        self.refresh_waveforms(window);
        prior.focus
    }

    pub(crate) fn reveal_music_change(
        &mut self,
        key: foil_project::review::music::MusicChangeKey,
        side: &foil_project::review::music::ChangeSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use foil_project::review::music::{ChannelProperty, MusicChangeKey};
        if matches!(key, MusicChangeKey::Channel(ChannelId::Mastering, _)) {
            self.side(Some(Side::Mastering), window, cx);
            return;
        }
        let clip =
            crate::comparison::change_clip(key, side).filter(|id| self.session.clip(*id).is_some());
        let track = side.track.filter(|id| self.session.channel(*id).is_some());
        self.panels.arrange();
        if let Some(id) = clip {
            self.select_clip(id, window, cx);
        } else if let Some(track) = track {
            self.select_channel(track, window, cx);
        }
        if let Some(range) = &side.range {
            let tempo = self.session.tempo();
            let first = tempo.beat_at(range.time.start);
            let last = tempo.beat_at(range.time.end);
            self.time.locate(first, first.max(last));
            if !self.transport.playing && !self.audition_playing() {
                self.seek(first, cx);
            }
        }
        match key {
            MusicChangeKey::Channel(_, ChannelProperty::Automation(param)) if track.is_some() => {
                if let foil_project::review::music::MusicValue::Automation {
                    changed: Some(point),
                    ..
                } = &side.value
                {
                    let beat = point.pulse() as f64 / MIDI_PPQ as f64;
                    self.time.locate(beat, beat + 1.);
                }
                self.show_automation_lane(Some(param), window, cx);
                return;
            }
            MusicChangeKey::Note(..) | MusicChangeKey::Cc(..) if clip.is_some() => {
                self.show_edit(window, cx);
                self.locate_piano_change(&side.value, window, cx);
            }
            MusicChangeKey::Take(..) if track.is_some() => self.show_takes(window, cx),
            MusicChangeKey::Channel(
                _,
                property @ (ChannelProperty::Value(_)
                | ChannelProperty::PlayOverlaps
                | ChannelProperty::TempoMode
                | ChannelProperty::Output
                | ChannelProperty::Sidechain(_)
                | ChannelProperty::Inserts
                | ChannelProperty::Mute
                | ChannelProperty::Solo
                | ChannelProperty::SoloSafe),
            ) if track.is_some() => {
                self.panels.set_dock(Some(Dock::Mix));
                self.reveal_mix_channel(track.expect("existing target"), window);
                if let ChannelProperty::Value(param) = property {
                    self.adjustments.focus_comparison_value(param, window, cx);
                }
            }
            MusicChangeKey::Tempo => self.adjustments.focus_comparison_tempo(window, cx),
            _ => {
                if let Some(id) = clip {
                    self.focus_timeline_clip(id, window, cx);
                } else if let Some(track) = track {
                    self.focus_timeline_channel(track, window, cx);
                } else {
                    self.time.focus_ruler(window, cx);
                }
            }
        }
        if let Some(track) = track {
            self.reveal_timeline_channel(track, window);
        }
        self.refresh_waveforms(window);
    }

    pub fn locate(&mut self, id: ChangeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self
            .session
            .review(self.transport.beat)
            .and_then(|review| review.rows.into_iter().find(|row| row.id == id))
        else {
            return;
        };
        let target = row.proposed;
        if self.previous_location.is_none() {
            self.previous_location = Some(EditLocation {
                channel: self.selected,
                clips: self.last_clips.clone(),
                viewport: self.time.viewport(),
                offset: self.lanes.offset(),
                dock: self.panels.dock,
                beat: self.transport.beat,
                focus: window.focused(cx),
            });
        }
        self.located = Some(id);
        self.panels.arrange();
        if let Some(c) = self.session.clips().iter().find(|c| {
            c.channel() == target.channel
                && c.beat_range(self.session.tempo()).contains(&target.start)
        }) {
            self.select_clip(c.id(), window, cx);
        } else {
            self.select_channel(target.channel, window, cx);
        }
        self.time.locate(target.start, target.end);
        self.focus_timeline_channel(target.channel, window, cx);
        if !self.transport.playing {
            self.seek(target.start, cx);
        } else {
            cx.notify();
        }
    }
    pub fn close_comparison(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prior) = self.previous_location.take() else {
            return;
        };
        self.located = None;
        self.selected = prior.channel;
        self.last_clips = prior.clips;
        self.panels.set_dock(prior.dock);
        self.panels.arrange();
        self.time.restore(prior.viewport);
        self.time
            .refresh_adaptive_grid(self.layout(window).timeline);
        self.lanes.set_offset(prior.offset);
        if let Some(focus) = prior.focus.filter(|f| f.is_rendered(window)) {
            focus.focus(window, cx);
        } else {
            self.focus_timeline_channel(prior.channel, window, cx);
        }
        if !self.transport.playing {
            self.seek(prior.beat, cx);
        } else {
            cx.notify();
        }
    }

    fn side_panel(&self, l: Layout, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::{
            browser::panel_tab_button,
            layout::{BROWSER_TAB_WIDTH, HeaderFit, HeaderTab},
        };
        let p = palette(cx);
        let showing_browser = self.panels.side == Some(Side::Browser);
        let demo = self.session.is_demo();
        let views = self.extension_view_entries();
        // Without extension panels the header keeps its fixed tabs.
        let (fit, active) = if views.is_empty() {
            (HeaderFit::all(0), None)
        } else {
            let active = match self.panels.side {
                Some(Side::Assistant) => Some(HeaderTab::Panel(0)),
                Some(Side::History) => Some(HeaderTab::Panel(1)),
                Some(Side::Analysis) => Some(HeaderTab::Panel(2)),
                Some(Side::Mastering) => Some(HeaderTab::Panel(3)),
                Some(Side::Tools) => self.selected_view_ix(&views).map(HeaderTab::Tool),
                Some(Side::Browser) | None => None,
            };
            let count = if demo { 2 } else { 4 };
            let width = l.side_width();
            (
                HeaderFit::new(width, showing_browser, count, views.len(), active),
                active,
            )
        };
        let tabs = row()
            .relative()
            .flex_none()
            .h(unit(PANEL_HEADER_HEIGHT))
            .bg(p.header)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top_0()
                    .h(px(1.))
                    .bg(p.header_edge),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(1.))
                    .bg(p.browser_tab_rule),
            );
        let tabs = if showing_browser && !fit.collapse_browser {
            tabs.child(self.browser_tabs(cx))
        } else {
            tabs.child(
                panel_tab_button(
                    "browser",
                    m::BROWSER.text(cx),
                    StudioIcon::Folder,
                    showing_browser,
                    cx,
                )
                .w(unit(BROWSER_TAB_WIDTH))
                .on_click(cx.listener(|a, _, w, cx| a.side(Some(Side::Browser), w, cx))),
            )
        };
        let mut tabs = tabs.child(div().flex_1());
        let analysis = (
            "analysis",
            m::ANALYSIS.text(cx),
            StudioIcon::Analysis,
            Side::Analysis,
        );
        for (id, name, icon, side) in [
            (
                "assistant",
                m::ASSISTANT.text(cx),
                StudioIcon::Assistant,
                Side::Assistant,
            ),
            (
                "history",
                m::HISTORY.text(cx),
                StudioIcon::History,
                Side::History,
            ),
        ]
        .into_iter()
        .chain((!demo).then_some(analysis))
        .chain((!demo).then_some((
            "mastering",
            m::mastering::MASTERING.text(cx),
            StudioIcon::Mastering,
            Side::Mastering,
        )))
        .enumerate()
        .filter_map(|(ix, tab)| fit.shows_panel(ix).then_some(tab))
        {
            tabs = tabs.child(
                panel_tab_button(id, name, icon, self.panels.side == Some(side), cx)
                    .on_click(cx.listener(move |a, _, w, cx| a.side(Some(side), w, cx))),
            );
        }
        for (ix, (tool, view)) in views.iter().enumerate() {
            if fit.shows_tool(ix) {
                let selected = active == Some(HeaderTab::Tool(ix));
                tabs = tabs.child(self.extension_view_tab(tool, view, selected, cx));
            }
        }
        if fit.overflow {
            let folded_active = active.is_some_and(|tab| !fit.shows(tab));
            tabs = tabs.child(self.side_overflow(fit, folded_active, cx));
        }
        let tabs = tabs.child(
            panel_tab_button(
                "close-side",
                m::CLOSE_PANEL.text(cx),
                StudioIcon::Close,
                false,
                cx,
            )
            .on_click(cx.listener(|a, _, w, cx| {
                if a.panels.side == Some(Side::Browser) {
                    a.browser_toggle(w, cx);
                } else {
                    a.side(None, w, cx);
                }
            })),
        );
        column()
            .relative()
            .size_full()
            .bg(p.panel)
            .overflow_hidden()
            .child(tabs)
            .child(match self.panels.side {
                Some(Side::Browser) => self.browser_panel(cx),
                Some(Side::Assistant) if !demo => self.assistant_panel(cx),
                Some(Side::Analysis) if !demo => self.analysis_panel(cx),
                Some(Side::Mastering) if !demo => self.mastering_panel(window, cx),
                Some(Side::Tools) if !demo => self.extension_panel(cx),
                _ => self.comparison(l, window, cx),
            })
            .into_any_element()
    }

    fn body(&self, l: Layout, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let inspector_column = l.inspector_column && l.show_inspector;
        let mut work = column()
            .w(unit(if inspector_column {
                l.dock_width
            } else {
                l.work
            }))
            .h_full()
            .flex_none()
            .overflow_hidden();
        if l.upper >= RULER_HEIGHT && (l.show_inspector || l.show_arrange) {
            let mut upper = row().items_stretch().flex_none().h(unit(l.upper));
            if l.show_inspector && !inspector_column {
                upper = upper.child(
                    column()
                        .w(unit(l.inspector))
                        .flex_none()
                        .bg(p.panel)
                        .capture_any_mouse_down(self.activate_on_press(PanelRegion::Inspector, cx))
                        .child(self.inspector(l, window, cx)),
                );
                if l.show_arrange {
                    upper = upper.child(panel_gutter(Axis::Horizontal, Some(Split::Inspector), p));
                }
            }
            if l.show_arrange {
                upper = upper.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .capture_any_mouse_down(self.activate_on_press(PanelRegion::Arrange, cx))
                        .child(self.timeline(l, window, cx)),
                );
            }
            work = work.child(upper);
        } else if l.split_dock && l.upper > 0. {
            work = work.child(div().h(unit(l.upper)).flex_none().bg(p.panel));
        }
        if l.show_side && l.right == 0. {
            if l.band > 0. {
                work = work.child(panel_gutter(Axis::Vertical, None, p));
            }
            work = work.child(
                div()
                    .flex_none()
                    .h(unit(if l.band > 0. { l.band } else { l.body }))
                    .capture_any_mouse_down(self.activate_on_press(PanelRegion::Side, cx))
                    .child(self.side_panel(l, window, cx)),
            );
        }
        if l.show_dock {
            let dock = if self.panels.dock == Some(Dock::Edit) {
                self.editor(l, window, cx)
            } else {
                self.mixer(l, window, cx)
            };
            if l.split_dock {
                work = work.child(panel_gutter(Axis::Vertical, Some(Split::Dock), p));
            }
            work = work.child(
                column()
                    .h(unit(l.dock))
                    .flex_none()
                    .overflow_hidden()
                    .bg(p.panel)
                    .capture_any_mouse_down(self.activate_on_press(PanelRegion::Dock, cx))
                    .child(dock),
            );
        }
        let work = if inspector_column {
            row()
                .items_stretch()
                .w(unit(l.work))
                .h_full()
                .flex_none()
                .child(
                    column()
                        .w(unit(l.inspector))
                        .flex_none()
                        .bg(p.panel)
                        .capture_any_mouse_down(self.activate_on_press(PanelRegion::Inspector, cx))
                        .child(self.inspector(l, window, cx)),
                )
                .child(panel_gutter(Axis::Horizontal, Some(Split::Inspector), p))
                .child(work)
        } else {
            row().flex_none().child(work)
        };
        // Studio Pro frames the content with an outer edge at the top and bottom of the gutter band
        // and a separate 1 pt edge around the content itself, all inside the 9 pt margins.
        let rem = window.rem_size();
        let edge = px(1.);
        let gutter = unit(GUTTER).to_pixels(rem);
        div()
            .w_full()
            .flex_none()
            .bg(p.gutter)
            .border_t_1()
            .border_b_1()
            .border_color(p.gutter_edge)
            .px(gutter - edge)
            .py(gutter - edge - edge)
            .child(
                row()
                    .relative()
                    .items_stretch()
                    .w_full()
                    .h(unit(l.body).to_pixels(rem) + edge + edge)
                    .border_1()
                    .border_color(p.gutter_edge)
                    .child(work)
                    .when(l.right > 0., |d| {
                        d.child(panel_gutter(Axis::Horizontal, Some(Split::Right), p))
                            .child(
                                div()
                                    .w(unit(l.right))
                                    .flex_none()
                                    .capture_any_mouse_down(
                                        self.activate_on_press(PanelRegion::Side, cx),
                                    )
                                    .child(self.side_panel(l, window, cx)),
                            )
                    })
                    .children(panel_rect(l, self.active_panel).map(|(x, y, w, h)| {
                        // 1 pt line centred in the gutter around the active panel.
                        div()
                            .absolute()
                            .left(unit(x - FOCUS_RING_OFFSET))
                            .top(unit(y - FOCUS_RING_OFFSET))
                            .w(unit(w + 2. * FOCUS_RING_OFFSET))
                            .h(unit(h + 2. * FOCUS_RING_OFFSET))
                            .border_1()
                            .border_color(p.gutter_grip)
                            .rounded(unit(FOCUS_RING_OFFSET))
                    })),
            )
    }

    fn activate_on_press(
        &self,
        region: PanelRegion,
        cx: &mut Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |app, _: &MouseDownEvent, _, cx| {
            if app.active_panel != region {
                app.active_panel = region;
                cx.notify();
            }
        })
    }

    fn title_identity(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        // Keep long names out of the native title bar's intrinsic minimum width.
        row()
            .w_0()
            .flex_grow(1.)
            .min_w_0()
            .gap_3()
            .overflow_hidden()
            .child(
                div()
                    .font_family(TITLE)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_sm()
                    .child("Foil"),
            )
            .when(self.session.is_demo(), |r| {
                r.child(div().text_sm().child(SONG)).child(BRANCH).child(
                    div()
                        .text_color(p.secondary)
                        .child(if self.session.dirty() {
                            m::DIRTY.text(cx)
                        } else {
                            m::SAVED.text(cx)
                        }),
                )
            })
            .when(!self.session.is_demo(), |r| {
                let branch = self.version_branch_name();
                let title = SharedString::from(self.project_title(cx));
                r.child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .gap_3()
                        .overflow_hidden()
                        .child(
                            div()
                                .id("project-title")
                                .role(Role::Label)
                                .test_support()
                                .flex_none()
                                .max_w_full()
                                .truncate()
                                .font_family(TITLE)
                                .text_sm()
                                .aria_label(title.clone())
                                .child(title.clone())
                                .tooltip(move |w, cx| Tooltip::new(title.clone()).build(w, cx)),
                        )
                        .child(
                            div()
                                .id("active-branch")
                                .role(Role::Label)
                                .test_support()
                                .min_w_0()
                                .truncate()
                                .text_color(p.secondary)
                                .aria_label(branch.clone())
                                .child(branch),
                        ),
                )
            })
    }

    fn footer(&self, l: Layout, window: &Window, cx: &mut Context<Self>) -> Div {
        use crate::layout::{FOOTER_GROUP_GAP, FOOTER_MARGIN};

        let p = palette(cx);
        let demo = self.session.is_demo();
        let show_performance = l.inline_performance() && self.selected_instrument();
        let show_capture = l.output_summary() && demo;
        let summary = self.output_summary(l.output_summary(), cx);
        let gap = unit(FOOTER_GROUP_GAP);
        row()
            .h(unit(TRANSPORT_HEIGHT))
            .flex_none()
            .px(unit(FOOTER_MARGIN))
            .bg(p.footer)
            .when(l.inline_views(), |d| {
                d.child(
                    chrome_group(p).mr(gap).child(
                        view_button(
                            "inspector",
                            StudioIcon::Inspector,
                            m::INSPECTOR.text(cx),
                            l.show_inspector,
                            cx,
                        )
                        .on_click(cx.listener(|a, _, w, cx| a.toggle_inspector(w, cx))),
                    ),
                )
            })
            .child(div().flex_1().min_w_0())
            .when(summary.is_some() || show_performance || show_capture, |d| {
                d.child(
                    chrome_group(p)
                        .mr(gap)
                        .when(show_performance, |d| d.child(self.performance_button(cx)))
                        .children(summary)
                        .when(show_capture, |d| {
                            d.child(
                                div()
                                    .id("capture-status")
                                    .test_support()
                                    .role(Role::Label)
                                    .aria_label(m::CAPTURE.text(cx))
                                    .text_color(p.caption)
                                    .child(m::CAPTURE.text(cx)),
                            )
                        }),
                )
            })
            .child(
                row()
                    .h_full()
                    .flex_none()
                    .gap(gap)
                    .child(self.transport_controls(l, window, cx))
                    .children(self.resume_output_control(cx))
                    .children(self.transport_settings(l, cx))
                    .when(l.inline_views(), |d| {
                        let output = if l.inline_audio_output() && !l.compact_transport() && !demo {
                            self.output_button(true, cx)
                        } else {
                            None
                        };
                        d.children(self.master_transport(output, cx))
                    }),
            )
            .child(div().flex_1().min_w_0())
            .when(l.inline_views(), |d| {
                d.child(
                    chrome_group(p)
                        .ml(gap)
                        .child(
                            view_button(
                                "edit",
                                StudioIcon::Pencil,
                                m::EDIT.text(cx),
                                l.show_dock && self.panels.dock == Some(Dock::Edit),
                                cx,
                            )
                            .on_click(cx.listener(|a, _, w, cx| a.toggle_dock(Dock::Edit, w, cx))),
                        )
                        .child(
                            view_button(
                                "single-channel",
                                StudioIcon::SingleChannel,
                                m::mixer::SINGLE_CHANNEL.text(cx),
                                self.single_channel_visible(l),
                                cx,
                            )
                            .on_click(
                                cx.listener(|a, _, w, cx| a.switch_dock(Dock::Mix, true, w, cx)),
                            ),
                        )
                        .child(
                            view_button(
                                "mix",
                                StudioIcon::Console,
                                m::MIX.text(cx),
                                self.console_visible(l),
                                cx,
                            )
                            .on_click(cx.listener(|a, _, w, cx| a.toggle_dock(Dock::Mix, w, cx))),
                        )
                        .child(
                            view_button(
                                "browser-toggle",
                                StudioIcon::Folder,
                                m::BROWSER.text(cx),
                                l.show_side && self.panels.side == Some(Side::Browser),
                                cx,
                            )
                            .on_click(cx.listener(|a, _, w, cx| a.browser_toggle(w, cx))),
                        ),
                )
            })
    }
}
impl Render for FoilApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.live.visible {
            self.render_live(window, cx)
        } else {
            self.render_arrange(window, cx).into_any_element()
        }
    }
}

impl FoilApp {
    fn render_arrange(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let l = self.layout(window);
        let p = palette(cx);
        let title = TitleBar::new()
            .h(unit(TITLE_HEIGHT))
            .bg(p.panel)
            .on_close_window(cx.listener(|app, _, w, cx| {
                if app.session.is_demo() || app.should_close(w, cx) {
                    w.remove_window();
                }
            }))
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .w_0()
                    .gap_3()
                    .px_3()
                    .child(self.title_identity(p, cx))
                    .when(self.extensions.safe_mode, |row| {
                        row.child(
                            div()
                                .id("extension-safe-mode")
                                .role(Role::Status)
                                .test_support()
                                .text_color(p.secondary)
                                .child(m::extensions::startup::SAFE.text(cx)),
                        )
                    })
                    .children(self.export_feedback(l.width < 768., cx))
                    .map(|row| {
                        if self.session.is_demo() {
                            row.child(m::ARRANGE.text(cx))
                        } else {
                            row.child(self.workspace_selector(cx))
                        }
                    }),
            );
        column()
            .size_full()
            .overflow_hidden()
            .bg(p.bg)
            .text_color(p.text)
            .font(theme::body_font())
            .text_size(theme::BODY_SIZE)
            .relative()
            .track_focus(&self.focus)
            .map(|root| self.clip_handlers(root, cx))
            .key_context(
                if self.mixer.overlay_open()
                    || self.adjustments.editing()
                    || self.import.modal()
                    || self.time.globals.modal()
                    || self.timing_form_open()
                    || self.audio_modal()
                    || self.document.modal()
                    || self.takes.link_open()
                    || self.recording_modal()
                    || self.replacing()
                    || self.settings.is_open()
                    || self.piano.form_open()
                    || self.version_dialog_open()
                    || self.parameter_picker_open()
                    || self.extension_modal()
                {
                    "FoilModal"
                } else {
                    "Foil"
                },
            )
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, w, cx| {
                if matches!(event.keystroke.key.as_str(), "r" | "i")
                    && !event.keystroke.modifiers.modified()
                    && !app.recording_modal()
                    && !app.audio_modal()
                    && !app.document.modal()
                    && !app.import.modal()
                    && !app.takes.link_open()
                    && !app.replacing()
                    && !app.mixer.overlay_open()
                    && !app.settings.is_open()
                    && !app.typing(w, cx)
                    && !app.composing(cx)
                {
                    if !event.is_held {
                        match event.keystroke.key.as_str() {
                            "i" if app.selected.is_source() => {
                                app.toggle_track_monitor(app.selected, w, cx)
                            }
                            "r" if app.selected_instrument() => {
                                app.toggle_track_arm(app.selected, w, cx)
                            }
                            "r" => app.request_recording(w, cx),
                            _ => return,
                        }
                    }
                    cx.stop_propagation();
                } else if app.extension_shortcut(event, w, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|app, _: &ToggleKeyboardPerformance, w, cx| {
                app.toggle_performance(w, cx)
            }))
            .on_action(cx.listener(|app, _: &AddAudioTrack, w, cx| app.add_audio_track(w, cx)))
            .on_action(cx.listener(|app, _: &ShowLive, w, cx| app.show_live(true, w, cx)))
            .on_action(cx.listener(|app, _: &AddInstrumentTrack, w, cx| {
                app.add_instrument_track(None, w, cx)
            }))
            .on_action(cx.listener(|app, _: &RecordingSetup, w, cx| {
                app.open_recording_setup(None, w, cx);
            }))
            .on_action(cx.listener(|app, action: &StartRecording, w, cx| {
                // Actions dispatch before raw key events; let the keyboard path inspect
                // KeyDownEvent::is_held before asking for microphone access.
                if action.keyboard {
                    cx.propagate();
                } else if !app.composing(cx) {
                    app.request_recording(w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &ToggleClick, _, cx| app.toggle_click(cx)))
            .on_action(
                cx.listener(|a, _: &UndoEdit, w, cx| a.navigate_history(Command::Undo, w, cx)),
            )
            .on_action(
                cx.listener(|a, _: &RedoEdit, w, cx| a.navigate_history(Command::Redo, w, cx)),
            )
            .on_action(cx.listener(|a, _: &Dismiss, w, cx| {
                let stopped_note_preview = a.dismiss_piano_preview(cx);
                if a.dismiss_palette_composition(w, cx)
                    || a.dismiss_channel_filter_composition(w, cx)
                    || a.dismiss_change_filter_composition(w, cx)
                    || a.dismiss_parameter_composition(w, cx)
                    || a.dismiss_group_name_composition(w, cx)
                {
                    return;
                }
                if a.composing(cx) {
                    cx.propagate();
                    return;
                }
                if !a.dismiss_extension_palette(w, cx)
                    && !a.dismiss_extension_consent(w, cx)
                    && !a.dismiss_preferences(w, cx)
                    && !a.cancel_global_form(w, cx)
                    && !a.cancel_timing_form(w, cx)
                    && !a.cancel_global_drag(cx)
                    && !a.dismiss_version_dialog(w, cx)
                    && !a.dismiss_parameter_picker(w, cx)
                    && !a.assistant_dismiss(w, cx)
                    && !a.cancel_replace(w, cx)
                    && !a.close_missing_media(w, cx)
                    && !a.close_link_tracks(w, cx)
                    && !a.close_export(w, cx)
                    && !a.close_print(w, cx)
                    && !a.close_tempo_analysis(w, cx)
                    && !a.close_recording_overlay(w, cx)
                    && !(a.import.modal() && a.cancel_import(w, cx))
                    && !a.close_piano_form(w, cx)
                    && !a.cancel_adjustment(w, cx)
                    && !a.dismiss_group_name(w, cx)
                    && !a.dismiss_mixer(w, cx)
                    && !a.dismiss_channel_filter(w, cx)
                    && !a.dismiss_change_filter(w, cx)
                    && !a.cancel_import(w, cx)
                    && !a.cancel_instrument_drop(w, cx)
                    && !a.cancel_instrument_choice(w, cx)
                    && !a.clear_drop_preview(cx)
                    && !a.dismiss_browser_preview(w, cx)
                    && !a.cancel_loop_drag(cx)
                    && !a.cancel_piano_gesture(cx)
                    && !stopped_note_preview
                    && !a.cancel_clip_gesture(cx)
                    && !(a.layout(w).show_side
                        && a.panels.side == Some(Side::History)
                        && a.close_music_comparison(w, cx))
                    && !a.clear_clip_selection(w, cx)
                {
                    let layout = a.layout(w);
                    if !layout.show_arrange && !layout.split_dock {
                        a.panels.arrange();
                        a.time.focus_ruler(w, cx);
                        a.resize_timeline(w);
                        a.refresh_waveforms(w);
                        cx.notify();
                    } else {
                        cx.propagate();
                    }
                }
            }))
            .on_action(cx.listener(|app, _: &OpenOutput, w, cx| {
                if !app.composing(cx) {
                    app.open_audio_output(w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &SetLoopStart, w, cx| app.set_loop_edge(false, w, cx)))
            .on_action(cx.listener(|app, _: &SetLoopEnd, w, cx| app.set_loop_edge(true, w, cx)))
            .on_action(cx.listener(|app, _: &LoopWholeSong, w, cx| app.set_whole_loop(w, cx)))
            .on_action(cx.listener(|app, _: &ReturnToZero, w, cx| app.return_to_zero(w, cx)))
            .on_action(cx.listener(|app, _: &ToggleLoop, w, cx| app.toggle_loop_control(w, cx)))
            .on_action(cx.listener(|app, _: &ImportWav, w, cx| {
                if !app.composing(cx) && !(w.last_input_was_keyboard() && app.typing(w, cx)) {
                    app.import_picker(false, w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &AddToTrack, w, cx| {
                if !app.composing(cx) && !(w.last_input_was_keyboard() && app.typing(w, cx)) {
                    app.import_picker(true, w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &NewProject, w, cx| {
                if !app.composing(cx) && !app.refuse_during_recording(cx) && app.allows_document() {
                    app.request(Next::New, w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &OpenProject, w, cx| {
                if !app.composing(cx) && !app.refuse_during_recording(cx) && app.allows_document() {
                    app.request(Next::Open, w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &SaveProject, w, cx| {
                if !app.composing(cx) && (app.allows_document() || app.recording_busy()) {
                    app.save_project(false, None, w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &SaveProjectAs, w, cx| {
                if !app.composing(cx) && !app.refuse_during_recording(cx) && app.allows_document() {
                    app.save_project(true, None, w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &LocateMissingMedia, w, cx| {
                if !app.composing(cx) && app.allows_document() {
                    app.open_missing_media(w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &CollectMedia, w, cx| {
                if !app.composing(cx) {
                    app.collect_media(w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &ImportMidi, w, cx| {
                if !app.composing(cx) {
                    app.midi_import_picker(w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &ExportMidi, w, cx| {
                if !app.composing(cx) {
                    app.open_midi_export(w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &ExportWav, w, cx| {
                if !app.composing(cx) {
                    app.open_export(false, w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &ExportStems, w, cx| {
                if !app.composing(cx) {
                    app.open_export(true, w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &CancelExport, _, cx| app.cancel_export(cx)))
            .on_action(cx.listener(|app, _: &OpenDemo, w, cx| app.open_demo(w, cx)))
            .on_action(cx.listener(|a, _: &PlayPause, w, cx| {
                if a.typing(w, cx) || a.composing(cx) || a.audio_modal() {
                    cx.propagate();
                } else if a.cancel_listening_preparation() {
                    cx.notify();
                } else {
                    a.toggle_play(cx);
                }
            }))
            .on_action(cx.listener(|a, _: &Arrange, w, cx| {
                a.cancel_clip_gesture(cx);
                a.end_adjustment_drag(w, cx);
                a.panels.arrange();
                a.refresh_browser_scope(w, cx);
                a.focus.focus(w, cx);
                a.resize_timeline(w);
                a.refresh_waveforms(w);
                cx.notify();
            }))
            .on_action(cx.listener(|a, _: &Inspector, w, cx| {
                if !a.composing(cx) && !a.audio_modal() {
                    a.toggle_inspector(w, cx);
                }
            }))
            .on_action(cx.listener(|a, _: &Overview, w, cx| a.toggle_overview(w, cx)))
            .on_action(cx.listener(|a, _: &ToggleFollow, w, cx| a.toggle_follow(w, cx)))
            .on_action(
                cx.listener(|a, _: &ChannelOverview, w, cx| a.toggle_channel_overview(w, cx)),
            )
            .on_action(cx.listener(|a, _: &SingleChannel, w, cx| {
                if !a.composing(cx) && !a.audio_modal() {
                    a.switch_dock(Dock::Mix, true, w, cx);
                }
            }))
            .on_action(cx.listener(|a, _: &Edit, w, cx| {
                if !a.composing(cx) && !a.audio_modal() {
                    a.toggle_dock(Dock::Edit, w, cx)
                }
            }))
            .on_action(cx.listener(|a, _: &ShowTakes, w, cx| a.show_takes(w, cx)))
            .on_action(cx.listener(|a, _: &Mix, w, cx| {
                if !a.composing(cx) && !a.audio_modal() {
                    a.toggle_dock(Dock::Mix, w, cx)
                }
            }))
            .on_action(cx.listener(|a, _: &Browser, w, cx| {
                if !a.composing(cx)
                    && !a.audio_modal()
                    && !a.import.modal()
                    && !a.browser_picker_open()
                {
                    a.browser_toggle(w, cx)
                }
            }))
            .on_action(cx.listener(|a, _: &ShowFiles, w, cx| a.show_files(w, cx)))
            .on_action(cx.listener(|a, _: &OpenExtensionCommands, w, cx| {
                a.open_extension_commands(w, cx);
            }))
            .on_action(cx.listener(|a, _: &Assistant, w, cx| a.side(Some(Side::Assistant), w, cx)))
            .on_action(cx.listener(|a, _: &History, w, cx| a.side(Some(Side::History), w, cx)))
            .on_action(cx.listener(|a, _: &Analysis, w, cx| {
                if !a.session.is_demo() {
                    a.side(Some(Side::Analysis), w, cx)
                }
            }))
            .on_action(cx.listener(|a, _: &Mastering, w, cx| {
                if !a.session.is_demo() {
                    a.side(Some(Side::Mastering), w, cx)
                }
            }))
            .on_action(cx.listener(|app, _: &SwitchTheme, _, cx| app.quick_theme(cx)))
            .on_action(cx.listener(|app, _: &OpenPreferences, w, cx| {
                app.open_preferences(Some(app.settings.trigger.clone()), w, cx);
            }))
            .on_action(cx.listener(|app, _: &ApplyPreferences, w, cx| {
                if app.settings.trap.is_focused(w) && !app.composing(cx) {
                    app.apply_preferences(w, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_drag_move(cx.listener(Self::preview_instrument_drop))
            .on_drag_move(cx.listener(|a, e: &DragMoveEvent<Split>, w, cx| {
                a.cancel_clip_gesture(cx);
                let split = *e.drag(cx);
                let rem_unit = unit(1.).to_pixels(w.rem_size());
                let at = e.event.position;
                let value = a
                    .layout(w)
                    .split_size(split, at.x / rem_unit, at.y / rem_unit);
                a.panels.resize(split, value);
                a.resize_timeline(w);
                a.refresh_waveforms(w);
                cx.notify();
            }))
            .child(title)
            .child(self.toolbar(l, cx))
            .child(self.body(l, window, cx))
            .child(self.footer(l, window, cx))
            .children(self.mixer_overlay(window, cx))
            .children(self.fade_events(cx))
            .children(self.numeric_overlay(window, cx))
            .children(self.global_form_overlay(window, cx))
            .children(self.timing_overlay(window, cx))
            .children(self.piano_overlay(cx))
            .children(self.import_overlay(cx))
            .children(self.recording_overlay(cx))
            .children(self.replace_overlay(cx))
            .children(self.missing_overlay(cx))
            .children(self.link_tracks_overlay(cx))
            .children(self.export_overlay(cx))
            .children(self.print_overlay(window, cx))
            .children(self.tempo_analysis_overlay(cx))
            .children(self.version_overlay(cx))
            .children(self.parameter_picker_overlay(cx))
            .children(self.preferences_overlay(cx))
            .children(self.extension_palette(cx))
            .children(self.extension_consent(cx))
    }
}
impl Render for Split {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}
fn window_units(window: &Window) -> (f32, f32) {
    let size = window.viewport_size();
    let rem_unit = unit(1.).to_pixels(window.rem_size());
    (size.width / rem_unit, size.height / rem_unit)
}

/// Studio Pro toolbar and bottom bar group: 39 pt bevelled box with a 1 pt highlight below.
pub(crate) fn chrome_group(p: Palette) -> Div {
    row()
        .flex_none()
        .h(unit(GROUP_HEIGHT))
        .gap_1()
        .px(unit(4.))
        .rounded(unit(8.))
        .border_1()
        .border_color(p.outline)
        .bg(p.group)
        .shadow(vec![BoxShadow {
            color: p.group_highlight,
            offset: point(px(0.), px(1.)),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: false,
        }])
}

fn view_button(
    id: &'static str,
    icon: StudioIcon,
    name: &'static str,
    open: bool,
    cx: &App,
) -> Button {
    let p = palette(cx);
    toolbar_icon_button(id, icon, name, cx)
        .tab_stop(true)
        .selected(open)
        .toggled(open)
        .when(open, |b| {
            b.bg(p.tool_selected).text_color(p.tool_selected_icon)
        })
}

const FOCUS_RING_OFFSET: f32 = 5.;

/// Bounds of a visible panel in content coordinates (x, y, width, height), matching `body`.
fn panel_rect(l: Layout, region: PanelRegion) -> Option<(f32, f32, f32, f32)> {
    let inspector_column = l.inspector_column && l.show_inspector;
    let has_upper = l.upper >= RULER_HEIGHT && (l.show_inspector || l.show_arrange);
    let (work_x, work_w) = if inspector_column {
        (l.inspector + GUTTER, l.dock_width)
    } else {
        (0., l.work)
    };
    let band_top = l.upper + if l.band > 0. { GUTTER } else { 0. };
    let band_height = if l.band > 0. { l.band } else { l.body };
    let side_band = l.show_side && l.right == 0.;
    let dock_top = if side_band {
        band_top + band_height
    } else {
        l.upper
    } + if l.split_dock { GUTTER } else { 0. };
    let rect = match region {
        PanelRegion::Inspector if inspector_column => (0., 0., l.inspector, l.body),
        PanelRegion::Inspector if l.show_inspector && has_upper => (0., 0., l.inspector, l.upper),
        PanelRegion::Arrange if l.show_arrange && has_upper => {
            let lead = if l.show_inspector && !inspector_column {
                l.inspector + GUTTER
            } else {
                0.
            };
            (work_x + lead, 0., work_w - lead, l.upper)
        }
        PanelRegion::Dock if l.show_dock => (work_x, dock_top, work_w, l.dock),
        PanelRegion::Side if l.show_side && l.right > 0. => {
            (l.work + SIDE_GUTTER, 0., l.right, l.body)
        }
        PanelRegion::Side if side_band => (work_x, band_top, work_w, band_height),
        _ => return None,
    };
    (rect.2 > 0. && rect.3 > 0.).then_some(rect)
}

fn panel_gutter(axis: Axis, split: Option<Split>, p: Palette) -> Div {
    let vertical_divider = axis == Axis::Horizontal;
    div()
        .relative()
        .flex_none()
        .bg(p.gutter)
        .border_color(p.gutter_edge)
        .map(|d| {
            if vertical_divider {
                let width = if split == Some(Split::Right) {
                    SIDE_GUTTER
                } else {
                    GUTTER
                };
                d.w(unit(width)).h_full().border_l_1().border_r_1()
            } else {
                d.h(unit(GUTTER)).w_full().border_t_1().border_b_1()
            }
        })
        .when_some(split, |d, split| {
            let id = match split {
                Split::Inspector => "resize-inspector",
                Split::Right => "resize-side",
                Split::Dock => "resize-dock",
            };
            d.child(
                div()
                    .absolute()
                    .size_full()
                    .map(|d| {
                        if vertical_divider {
                            d.left(relative(0.5))
                        } else {
                            d.top(relative(0.5))
                        }
                    })
                    .child(
                        resize_handle(id, axis)
                            // Studio Pro draws no grip; the focus ring is the only line in a gutter.
                            .with_appearance(Rc::new(|_, _, _| Some(div().into_any_element())))
                            .on_drag(split, |s, _, _, cx| cx.new(|_| *s)),
                    ),
            )
        })
}
