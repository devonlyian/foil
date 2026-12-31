use std::{
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use foil_ai::provider::{ConnectionId, ConnectionProfile, PublishProfiles, SettingsPublishError};
use foil_registry::packs::Colors;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    arrange::FoilApp,
    connections::{ConnectionSelector, ConnectionService},
    import::RequestFocus,
    messages::{self, Locale, Message, Notice, output, preferences as m, project, recording},
    theme,
};

actions!(foil, [OpenPreferences, ApplyPreferences]);

mod packs;
mod panel;

pub(crate) use packs::PackProblem;
pub(crate) use panel::{settings_choice, settings_group, settings_readout};

#[cfg(test)]
mod tests;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        "enter",
        ApplyPreferences,
        Some("FoilSettings"),
    )]);
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Language {
    #[default]
    System,
    Ko,
    En,
    #[serde(untagged)]
    Pack(PackLanguage),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PackLanguage {
    pack: String,
    locale: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Settings {
    language: Language,
    theme: ThemeMode,
    /// `publisher.name/theme` for each family, or the built-in theme.
    light: Option<String>,
    dark: Option<String>,
}

impl Settings {
    fn slot(&self, dark: bool) -> Option<&str> {
        if dark { &self.dark } else { &self.light }.as_deref()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    version: u32,
    language: Language,
    theme: ThemeMode,
    light: String,
    dark: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connections: Option<ConnectionSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external: Option<ExternalSettings>,
    #[serde(default, rename = "codex_executable", skip_serializing)]
    _legacy_codex_executable: Option<serde::de::IgnoredAny>,
}

/// Access for other apps on this computer. Permissions stay here rather than in projects, so
/// opening someone else's project never brings one along.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExternalSettings {
    pub(crate) enabled: bool,
    pub(crate) port: Option<u16>,
    /// Identifies the access token in the credential store.
    pub(crate) credential: ConnectionId,
    /// Projects that accept edit proposals, oldest first.
    pub(crate) projects: Vec<Uuid>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConnectionSettings {
    profiles: Vec<ConnectionProfile>,
    selected: Option<ConnectionId>,
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self {
            version: VERSION,
            language: Language::default(),
            theme: ThemeMode::default(),
            light: LIGHT_SLOT.into(),
            dark: DARK_SLOT.into(),
            connections: None,
            external: None,
            _legacy_codex_executable: None,
        }
    }
}

impl SettingsFile {
    fn uses_packs(&self) -> bool {
        matches!(self.language, Language::Pack(_))
            || self.light != LIGHT_SLOT
            || self.dark != DARK_SLOT
    }
}

const LIGHT_SLOT: &str = "light";
const DARK_SLOT: &str = "dark";
const VERSION: u32 = 5;

/// The pack theme in a slot, or `None` for the slot's built-in theme.
fn pack_theme(slot: &str, built_in: &str) -> Option<String> {
    (slot != built_in).then(|| slot.to_owned())
}

#[derive(Debug)]
enum Problem {
    NoPath,
    Unreadable(io::Error),
    Invalid,
    Unwritable(io::Error),
}

impl Problem {
    fn label(&self, path: Option<&Path>, locale: Locale) -> String {
        let Some(path) = path else {
            return m::NO_PATH.in_locale(locale).to_owned();
        };
        match self {
            Self::NoPath => m::NO_PATH.in_locale(locale).to_owned(),
            Self::Unreadable(e) => format!("{}\n{e}", m::unreadable(locale, path)),
            Self::Invalid => m::invalid(locale, path),
            Self::Unwritable(e) => format!("{}\n{e}", m::unwritable(locale, path)),
        }
    }
}

fn read_settings(path: &Path) -> Result<SettingsFile, Problem> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(SettingsFile::default()),
        Err(error) => return Err(Problem::Unreadable(error)),
        Ok(meta) if !meta.is_file() => return Err(Problem::Invalid),
        Ok(_) => {}
    }
    let file = File::open(path).map_err(Problem::Unreadable)?;
    let wire: SettingsFile = serde_json::from_reader(BufReader::new(file)).map_err(|error| {
        if let Some(kind) = error.io_error_kind() {
            Problem::Unreadable(io::Error::new(kind, error))
        } else {
            Problem::Invalid
        }
    })?;
    match wire.version {
        1..=3 if wire.uses_packs() => Err(Problem::Invalid),
        1..=4 if wire.external.is_some() => Err(Problem::Invalid),
        1 if wire.connections.is_none() && wire._legacy_codex_executable.is_none() => Ok(wire),
        2 | 3 => Ok(wire),
        4 | VERSION
            if (wire.light == LIGHT_SLOT || wire.light.contains('/'))
                && (wire.dark == DARK_SLOT || wire.dark.contains('/')) =>
        {
            Ok(wire)
        }
        _ => Err(Problem::Invalid),
    }
}

#[derive(Clone, Default)]
pub(crate) struct SettingsWriter {
    path: Option<Arc<Path>>,
    gate: Arc<Mutex<()>>,
}

impl SettingsWriter {
    fn appearance(&self, settings: Settings) -> Result<(), Problem> {
        self.write(|file| {
            file.language = settings.language;
            file.theme = settings.theme;
            file.light = settings.light.unwrap_or_else(|| LIGHT_SLOT.into());
            file.dark = settings.dark.unwrap_or_else(|| DARK_SLOT.into());
        })
    }

    pub(crate) fn external(&self, settings: &ExternalSettings) -> Result<(), Notice> {
        self.write(|file| file.external = Some(settings.clone()))
            .map_err(|problem| {
                let path = self.path.clone();
                Notice::formatted(move |locale| problem.label(path.as_deref(), locale))
            })
    }

    pub(crate) fn connections(
        &self,
        selected: Arc<Mutex<Option<ConnectionId>>>,
        select: Option<ConnectionId>,
        replace: Option<ConnectionId>,
    ) -> PublishProfiles {
        let writer = self.clone();
        Box::new(move |profiles| {
            let mut next = None;
            writer
                .write(|file| {
                    let old = file.connections.take().unwrap_or_default();
                    let selection = select.or(old.selected);
                    next = selection.and_then(|id| {
                        if replace == Some(id) {
                            // The registry preserves order when replacing a credential.
                            old.profiles
                                .iter()
                                .position(|profile| profile.id == id)
                                .and_then(|ix| profiles.get(ix))
                                .map(|profile| profile.id)
                        } else {
                            profiles
                                .iter()
                                .any(|profile| profile.id == id)
                                .then_some(id)
                        }
                    });
                    file.connections = Some(ConnectionSettings {
                        profiles: profiles.to_vec(),
                        selected: next,
                    });
                })
                .map_err(|_| SettingsPublishError)?;
            *selected.lock().unwrap_or_else(|error| error.into_inner()) = next;
            Ok(())
        })
    }

    fn write(&self, update: impl FnOnce(&mut SettingsFile)) -> Result<(), Problem> {
        let path = self.path.as_deref().ok_or(Problem::NoPath)?;
        let _guard = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        // Re-read before publishing: preserve the other settings section and
        // don't overwrite a file that was damaged or replaced externally.
        let mut file = read_settings(path)?;
        file.version = VERSION;
        update(&mut file);
        publish_settings(path, &file)
    }
}

fn publish_settings(path: &Path, settings: &SettingsFile) -> Result<(), Problem> {
    if path
        .metadata()
        .is_ok_and(|meta| meta.permissions().readonly())
    {
        return Err(Problem::Unwritable(io::Error::from(
            io::ErrorKind::PermissionDenied,
        )));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(Problem::Unwritable)?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(Problem::Unwritable)?;
    serde_json::to_writer(&mut file, settings)
        .map_err(|error| Problem::Unwritable(error.into()))?;
    file.flush().map_err(Problem::Unwritable)?;
    file.as_file().sync_all().map_err(Problem::Unwritable)?;
    file.persist(path)
        .map_err(|error| Problem::Unwritable(error.error))?;
    Ok(())
}

#[derive(Clone)]
struct Save {
    id: u64,
    settings: Settings,
}

#[derive(Default)]
pub(crate) struct Preferences {
    writer: SettingsWriter,
    packs: packs::Packs,
    connections: ConnectionService,
    connection_generation: u64,
    external: ExternalSettings,
    system_locale: Locale,
    locale: Locale,
    appearance: WindowAppearance,
    saved: Settings,
    owner: Option<WindowId>,
    preview: Option<Settings>,
    pending: Option<Save>,
    writing: Option<Save>,
    next_id: u64,
    completed: Option<(u64, bool)>,
    problem: Option<Problem>,
}

impl Global for Preferences {}

impl Preferences {
    pub(crate) fn load(path: Option<PathBuf>, system_tag: Option<&str>) -> Self {
        let path = path.map(Arc::<Path>::from);
        let result = path
            .as_deref()
            .ok_or(Problem::NoPath)
            .and_then(read_settings);
        let (file, problem) = match result {
            Ok(settings) => (settings, None),
            Err(problem) => (SettingsFile::default(), Some(problem)),
        };
        let connection_settings = file.connections.unwrap_or_default();
        let writer = SettingsWriter {
            path,
            ..SettingsWriter::default()
        };
        let connections = ConnectionService::new(
            connection_settings.profiles,
            connection_settings.selected,
            writer.clone(),
        );
        Self {
            writer,
            connections,
            external: file.external.unwrap_or_default(),
            system_locale: Locale::system(system_tag),
            saved: Settings {
                language: file.language,
                theme: file.theme,
                light: pack_theme(&file.light, LIGHT_SLOT),
                dark: pack_theme(&file.dark, DARK_SLOT),
            },
            problem,
            ..Self::default()
        }
    }

    pub(crate) fn initialize(cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
        }
        let appearance = cx.window_appearance();
        let preferences = cx.global_mut::<Self>();
        preferences.appearance = appearance;
        preferences.locale = preferences.resolved_locale();
        let (dark, colors) = preferences.resolved_theme();
        theme::change(dark, colors, cx);
        gpui_kit::component::set_locale(Self::locale(cx).tag());
    }

    fn displayed(&self) -> &Settings {
        let requested = || self.pending.as_ref().or(self.writing.as_ref());
        self.preview
            .as_ref()
            .or_else(|| requested().map(|save| &save.settings))
            .unwrap_or(&self.saved)
    }

    pub(crate) fn locale(cx: &App) -> Locale {
        cx.global::<Self>().locale
    }

    fn resolved_locale(&self) -> Locale {
        match &self.displayed().language {
            Language::System => self.system_locale,
            Language::Ko => Locale::Ko,
            Language::En => Locale::En,
            Language::Pack(choice) => self
                .packs
                .locale(choice)
                .unwrap_or_else(|| Locale::fallback(&choice.locale)),
        }
    }

    fn resolved_theme(&self) -> (bool, Option<Colors>) {
        let dark = self.dark();
        let slot = self.displayed().slot(dark);
        (dark, slot.and_then(|id| self.packs.colors(id, dark)))
    }

    fn dark(&self) -> bool {
        match self.displayed().theme {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => matches!(
                self.appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        }
    }

    fn sync(cx: &mut App) {
        let preferences = cx.global_mut::<Self>();
        preferences.locale = preferences.resolved_locale();
        let (dark, colors) = preferences.resolved_theme();
        let language = preferences.locale.tag();
        if &*gpui_kit::component::locale() != language {
            gpui_kit::component::set_locale(language);
        }
        if theme::dark(cx) != dark || !theme::is_active(dark, colors, cx) {
            theme::change(dark, colors, cx);
        } else {
            cx.refresh_windows();
        }
    }

    fn appearance_changed(appearance: WindowAppearance, cx: &mut App) {
        let preferences = cx.global_mut::<Self>();
        preferences.appearance = appearance;
        if preferences.displayed().theme == ThemeMode::System {
            Self::sync(cx);
        }
    }

    fn request(settings: Settings, cx: &mut App) -> u64 {
        let preferences = cx.global_mut::<Self>();
        preferences.next_id += 1;
        let id = preferences.next_id;
        preferences.pending = Some(Save { id, settings });
        preferences.preview = None;
        Self::sync(cx);
        Self::start_write(cx);
        id
    }

    fn start_write(cx: &mut App) {
        let preferences = cx.global_mut::<Self>();
        if preferences.writing.is_some() {
            return;
        }
        let Some(save) = preferences.pending.take() else {
            return;
        };
        preferences.writing = Some(save.clone());
        let writer = preferences.writer.clone();
        let settings = save.settings.clone();
        let result = cx.background_spawn(async move { writer.appearance(settings) });
        cx.spawn(async move |cx| {
            let result = result.await;
            cx.update(move |cx| {
                let preferences = cx.global_mut::<Self>();
                preferences.writing = None;
                if result.is_ok() {
                    preferences.saved = save.settings;
                }
                // An earlier write still advances the disk baseline, but never
                // replaces a newer request's preview or error state.
                if preferences.pending.is_none() {
                    preferences.completed = Some((save.id, result.is_ok()));
                    preferences.problem = result.err();
                    Self::sync(cx);
                }
                Self::start_write(cx);
            });
        })
        .detach();
    }

    pub(crate) fn connections(cx: &App) -> ConnectionService {
        cx.global::<Self>().connections.clone()
    }

    /// As saved when the app started. The window keeps the current settings.
    pub(crate) fn external(cx: &App) -> ExternalSettings {
        cx.global::<Self>().external.clone()
    }

    pub(crate) fn writer(cx: &App) -> SettingsWriter {
        cx.global::<Self>().writer.clone()
    }

    pub(crate) fn connection_changed(cx: &mut App) {
        cx.global_mut::<Self>().connection_generation += 1;
    }

    #[cfg(test)]
    pub(crate) fn override_connections(&mut self, configure: impl FnOnce(&mut ConnectionService)) {
        configure(&mut self.connections);
    }

    pub(crate) fn problem_label(cx: &App) -> Option<String> {
        let prefs = cx.global::<Self>();
        prefs
            .problem
            .as_ref()
            .map(|error| error.label(prefs.writer.path.as_deref(), Self::locale(cx)))
    }
}

struct Draft {
    settings: Settings,
    restore: RequestFocus,
    request: Option<SaveRequest>,
    page: Page,
    general_tab: GeneralTab,
    audio_tab: AudioTab,
}

struct SaveRequest {
    id: u64,
    close: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    General,
    Audio,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GeneralTab {
    General,
    Display,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AudioTab {
    Device,
    Processing,
}

enum Subpage {
    Connections(Entity<ConnectionSelector>),
    Extensions(Box<packs::ExtensionsPage>),
    External,
}

pub(crate) struct SettingsWindow {
    draft: Option<Draft>,
    subpage: Option<Subpage>,
    connections_trigger: FocusHandle,
    extensions_trigger: FocusHandle,
    external_trigger: FocusHandle,
    pub(crate) trap: FocusHandle,
    pub(crate) trigger: FocusHandle,
    locale: Locale,
    _appearance: Subscription,
    _preferences: Subscription,
    _closed: Subscription,
}

impl SettingsWindow {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let id = window.window_handle().window_id();
        Self {
            draft: None,
            subpage: None,
            connections_trigger: cx.focus_handle().tab_stop(true),
            extensions_trigger: cx.focus_handle().tab_stop(true),
            external_trigger: cx.focus_handle().tab_stop(true),
            trap: cx.focus_handle(),
            trigger: cx.focus_handle().tab_stop(true),
            locale: Locale::get(cx),
            _appearance: cx.observe_window_appearance(window, |_, window, cx| {
                Preferences::appearance_changed(window.appearance(), cx);
            }),
            _preferences: cx.observe_global_in::<Preferences>(window, |app, window, cx| {
                app.preferences_changed(window, cx);
            }),
            _closed: cx.on_window_closed(move |cx, closed| {
                if closed == id {
                    let prefs = cx.global_mut::<Preferences>();
                    if prefs.owner == Some(id) {
                        prefs.owner = None;
                        prefs.preview = None;
                        Preferences::sync(cx);
                    }
                }
            }),
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    fn connections(&self) -> Option<&Entity<ConnectionSelector>> {
        match &self.subpage {
            Some(Subpage::Connections(view)) => Some(view),
            _ => None,
        }
    }

    pub(crate) fn composing(&self, cx: &App) -> bool {
        self.connections()
            .is_some_and(|view| view.read(cx).composing(cx))
    }

    pub(crate) fn typing(&self, window: &Window, cx: &App) -> bool {
        self.connections()
            .is_some_and(|view| view.read(cx).typing(window, cx))
    }
}

impl FoilApp {
    fn preferences_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_assistant_authority(cx);
        let locale = Locale::get(cx);
        if self.settings.locale != locale {
            self.settings.locale = locale;
            self.adjustments.relocalize(&self.session, cx);
            self.browser.relocalize(window, cx);
            self.mixer.relocalize(window, cx);
            self.relocalize_change_filter(window, cx);
            self.draft.update(cx, |input, cx| {
                input.set_placeholder(messages::DRAFT.text(cx), window, cx)
            });
            self.assistant.relocalize(window, cx);
            self.sync_title(window, cx);
        }
        if let (Some(draft), Some((id, ok))) = (
            &mut self.settings.draft,
            cx.global::<Preferences>().completed,
        ) && draft
            .request
            .as_ref()
            .is_some_and(|request| request.id == id)
            && let Some(request) = draft.request.take()
        {
            if ok {
                self.finish_preferences(request.close, window, cx);
            } else {
                self.select_general_preferences(window, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn open_preferences(
        &mut self,
        restore: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_preferences(Page::General, restore, window, cx);
    }

    pub(crate) fn open_audio_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_preferences(Page::Audio, window.focused(cx), window, cx);
    }

    fn begin_preferences(
        &mut self,
        page: Page,
        restore: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preferences = cx.global::<Preferences>();
        if preferences.owner.is_some()
            || preferences.pending.is_some()
            || preferences.writing.is_some()
            || self.composing(cx)
            || self.audio_modal()
            || self.recording_modal()
            || self.document.modal()
            || self.document.prompt.is_some()
            || matches!(
                self.document.busy,
                Some(crate::document::Busy::Opening | crate::document::Busy::RecoveringRecording)
            )
            || self.import.busy()
            || self.import.modal()
            || self.takes.link_open()
            || self.parameter_picker_open()
            || self.replacing()
            || self.mixer.overlay_open()
            || self.adjustments.editing()
        {
            return;
        }
        let settings = preferences.saved.clone();
        self.settings.draft = Some(Draft {
            settings,
            restore: RequestFocus(restore),
            request: None,
            page,
            general_tab: GeneralTab::General,
            audio_tab: AudioTab::Device,
        });
        cx.global_mut::<Preferences>().owner = Some(window.window_handle().window_id());
        if page == Page::Audio {
            self.ensure_output_draft(window, cx);
        }
        self.settings.trap.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn recording_setup_blocked(&self, cx: &App) -> Option<Message> {
        let draft = self.settings.draft.as_ref()?;
        if draft.request.is_some() {
            Some(m::SAVING)
        } else if matches!(self.document.busy, Some(crate::document::Busy::Saving)) {
            Some(project::SAVING)
        } else if self.exporting() {
            Some(project::EXPORTING)
        } else if self.output_applying() {
            Some(output::APPLYING)
        } else if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.task_pending())
        {
            Some(output::REFRESHING)
        } else if self.composing(cx) {
            Some(m::FINISH_TYPING)
        } else if self.recording_busy()
            || self.recording_permission_pending()
            || self.recording_modal()
            || self.document.busy.is_some()
        {
            Some(recording::BUSY)
        } else if self.transport.playing {
            Some(recording::STOP_SETUP)
        } else if self.general_preferences_changed(draft, cx) || self.output_draft_changed() {
            Some(m::APPLY_OR_CANCEL)
        } else {
            None
        }
    }

    pub(crate) fn open_recording_from_preferences(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .settings
            .draft
            .as_ref()
            .is_some_and(|draft| draft.page == Page::Audio && draft.audio_tab == AudioTab::Device)
            || self.recording_setup_blocked(cx).is_some()
        {
            return;
        }
        let track = self
            .session
            .channel(self.selected)
            .into_iter()
            .chain(self.session.channels())
            .find(|channel| channel.is_audio_track())
            .map(foil_project::session::Channel::id);
        self.close_preferences(window, cx);
        self.open_recording_setup(track, window, cx);
    }

    fn close_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.output_applying() {
            return true;
        }
        let Some(draft) = self.settings.draft.take() else {
            return false;
        };
        let used_audio = self.audio_modal();
        self.discard_output_draft();
        self.settings.subpage = None;
        let preferences = cx.global_mut::<Preferences>();
        preferences.owner = None;
        if preferences.preview.take().is_some() {
            Preferences::sync(cx);
        }
        let fallback = if used_audio {
            &self.focus
        } else {
            &self.settings.trigger
        };
        draft.restore.restore(fallback, window, cx);
        cx.notify();
        true
    }

    fn ensure_output_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.audio_modal() {
            self.begin_output_draft(window, cx);
        }
    }

    fn select_general_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.settings.draft
            && draft.page != Page::General
        {
            draft.page = Page::General;
            self.settings.trap.focus(window, cx);
        }
    }

    pub(crate) fn select_audio_device_preferences(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = &mut self.settings.draft
            && (draft.page != Page::Audio || draft.audio_tab != AudioTab::Device)
        {
            draft.page = Page::Audio;
            draft.audio_tab = AudioTab::Device;
            self.settings.trap.focus(window, cx);
            cx.notify();
        }
    }

    fn open_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = Preferences::connections(cx);
        let selector = cx.new(|cx| ConnectionSelector::new(service, cx));
        selector.update(cx, |selector, cx| selector.focus(window, cx));
        self.settings.subpage = Some(Subpage::Connections(selector));
        cx.notify();
    }

    fn open_external(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.external.opened();
        self.settings.subpage = Some(Subpage::External);
        self.settings.trap.focus(window, cx);
        cx.notify();
    }

    fn back_from_subpage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let trigger = match self.settings.subpage.take() {
            Some(Subpage::Connections(_)) => &self.settings.connections_trigger,
            Some(Subpage::Extensions(_)) => &self.settings.extensions_trigger,
            Some(Subpage::External) => &self.settings.external_trigger,
            None => return,
        };
        trigger.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn dismiss_preferences(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let handled = match &mut self.settings.subpage {
            Some(Subpage::Connections(view)) => {
                let view = view.clone();
                view.update(cx, |selector, cx| selector.dismiss(window, cx))
            }
            Some(Subpage::Extensions(page)) => page.cancel(&mut self.extensions, window, cx),
            Some(Subpage::External) => false,
            None => return self.close_preferences(window, cx),
        };
        if handled {
            cx.notify();
        } else {
            self.back_from_subpage(window, cx);
        }
        true
    }

    fn preview_preferences(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        let Some(draft) = self
            .settings
            .draft
            .as_mut()
            .filter(|draft| draft.request.is_none())
        else {
            return;
        };
        change(&mut draft.settings);
        cx.global_mut::<Preferences>().preview = Some(draft.settings.clone());
        Preferences::sync(cx);
        cx.notify();
    }

    pub(crate) fn apply_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_preferences(true, window, cx);
    }

    fn submit_preferences(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.subpage.is_some() || self.composing(cx) {
            cx.propagate();
            return;
        }
        let Some(draft) = self.settings.draft.as_ref() else {
            return;
        };
        if draft.request.is_some() || self.output_applying() {
            return;
        }
        if !self.output_commit_ready(draft.page == Page::Audio) {
            self.select_audio_device_preferences(window, cx);
            return;
        }
        if self.general_preferences_changed(draft, cx) {
            let id = Preferences::request(draft.settings.clone(), cx);
            if let Some(draft) = &mut self.settings.draft {
                draft.request = Some(SaveRequest { id, close });
            }
            cx.notify();
        } else {
            self.finish_preferences(close, window, cx);
        }
    }

    fn general_preferences_changed(&self, draft: &Draft, cx: &App) -> bool {
        let preferences = cx.global::<Preferences>();
        draft.settings != preferences.saved
            || (draft.page == Page::General && preferences.problem.is_some())
    }

    fn finish_preferences(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.output_draft_changed() {
            self.commit_output_draft(close, window, cx);
        } else {
            self.finish_output_preferences(close, window, cx);
        }
    }

    pub(crate) fn finish_output_preferences(
        &mut self,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if close {
            self.close_preferences(window, cx);
        }
    }

    pub(crate) fn quick_theme(&mut self, cx: &mut Context<Self>) {
        let preferences = cx.global::<Preferences>();
        if preferences.owner.is_some() {
            return;
        }
        let mut settings = preferences.displayed().clone();
        settings.theme = if preferences.dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        Preferences::request(settings, cx);
    }
}
