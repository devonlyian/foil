use std::{
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use foil_ai::provider::{
    ConnectionId, ConnectionProfile, PublishCodexExecutable, PublishProfiles, SettingsPublishError,
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{Disableable as _, button::ButtonVariants as _},
    prelude::*,
    *,
};
use serde::{Deserialize, Serialize};

use crate::{
    arrange::{FoilApp, button, column, row},
    connections::{ConnectionSelector, ConnectionService},
    import::{RequestFocus, import_backdrop, import_card},
    messages::{self, Locale, Message, preferences as m},
    output::choice_row,
    theme,
};

actions!(foil, [OpenPreferences, ApplyPreferences]);

#[cfg(test)]
mod tests;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        "enter",
        ApplyPreferences,
        Some("FoilSettings"),
    )]);
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Language {
    #[default]
    System,
    Ko,
    En,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Settings {
    language: Language,
    theme: ThemeMode,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    version: u32,
    language: Language,
    theme: ThemeMode,
    light: LightSlot,
    dark: DarkSlot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connections: Option<ConnectionSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codex_executable: Option<PathBuf>,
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
            light: LightSlot::Light,
            dark: DarkSlot::Dark,
            connections: None,
            codex_executable: None,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum LightSlot {
    Light,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum DarkSlot {
    Dark,
}

const VERSION: u32 = 3;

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
        let path = path.to_string_lossy();
        match self {
            Self::NoPath => m::NO_PATH.in_locale(locale).to_owned(),
            Self::Unreadable(e) => format!("{}\n{e}", m::unreadable(locale, &path)),
            Self::Invalid => m::invalid(locale, &path),
            Self::Unwritable(e) => format!("{}\n{e}", m::unwritable(locale, &path)),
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
        1 if wire.connections.is_none() && wire.codex_executable.is_none() => Ok(wire),
        2 if wire.codex_executable.is_none() => Ok(wire),
        VERSION
            if wire
                .codex_executable
                .as_ref()
                .is_none_or(|path| path.is_absolute()) =>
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

    pub(crate) fn codex_executable(&self) -> PublishCodexExecutable {
        let writer = self.clone();
        Box::new(move |path| {
            writer
                .write(|file| file.codex_executable = Some(path.to_owned()))
                .map_err(|_| SettingsPublishError)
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

#[derive(Clone, Copy)]
struct Save {
    id: u64,
    settings: Settings,
}

#[derive(Default)]
pub(crate) struct Preferences {
    writer: SettingsWriter,
    connections: ConnectionService,
    connection_generation: u64,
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
            file.codex_executable,
            writer.clone(),
        );
        Self {
            writer,
            connections,
            system_locale: Locale::system(system_tag),
            saved: Settings {
                language: file.language,
                theme: file.theme,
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
        theme::change(preferences.dark(), cx);
        gpui_kit::component::set_locale(Self::locale(cx).tag());
    }

    fn displayed(&self) -> Settings {
        self.preview
            .or_else(|| self.pending.or(self.writing).map(|save| save.settings))
            .unwrap_or(self.saved)
    }

    pub(crate) fn locale(cx: &App) -> Locale {
        cx.global::<Self>().locale
    }

    fn resolved_locale(&self) -> Locale {
        match self.displayed().language {
            Language::System => self.system_locale,
            Language::Ko => Locale::Ko,
            Language::En => Locale::En,
        }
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
        let dark = preferences.dark();
        let language = preferences.locale.tag();
        if &*gpui_kit::component::locale() != language {
            gpui_kit::component::set_locale(language);
        }
        if theme::dark(cx) != dark {
            theme::change(dark, cx);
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
        preferences.writing = Some(save);
        let writer = preferences.writer.clone();
        let result = cx.background_spawn(async move { writer.appearance(save.settings) });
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
    request: Option<u64>,
}

pub(crate) struct SettingsWindow {
    draft: Option<Draft>,
    connections: Option<Entity<ConnectionSelector>>,
    connections_trigger: FocusHandle,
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
            connections: None,
            connections_trigger: cx.focus_handle().tab_stop(true),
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

    pub(crate) fn composing(&self, cx: &App) -> bool {
        self.connections
            .as_ref()
            .is_some_and(|view| view.read(cx).composing(cx))
    }

    pub(crate) fn typing(&self, window: &Window, cx: &App) -> bool {
        self.connections
            .as_ref()
            .is_some_and(|view| view.read(cx).typing(window, cx))
    }
}

fn choose_language(
    app: &mut FoilApp,
    language: Language,
    _: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    app.preview_preferences(cx, |settings| settings.language = language);
}

fn choose_theme(app: &mut FoilApp, theme: ThemeMode, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.preview_preferences(cx, |settings| settings.theme = theme);
}

type Choices<T> = (&'static str, Vec<(String, bool, Option<T>)>);

fn choices<T: Copy + PartialEq, const N: usize>(
    choices: [(T, Message); N],
    selected: T,
    cx: &App,
) -> Choices<T> {
    let mut label = "";
    let entries = choices
        .into_iter()
        .map(|(choice, message)| {
            let text = message.text(cx);
            let checked = choice == selected;
            if checked {
                label = text;
            }
            (text.to_owned(), checked, Some(choice))
        })
        .collect();
    (label, entries)
}

impl FoilApp {
    fn preferences_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_assistant_authority(cx);
        let locale = Locale::get(cx);
        if self.settings.locale != locale {
            self.settings.locale = locale;
            self.adjustments.relocalize(&self.session, cx);
            let search = if self.session.is_demo() {
                messages::SEARCH.text(cx)
            } else {
                messages::import::MEDIA_SEARCH.text(cx)
            };
            self.browser
                .input
                .update(cx, |input, cx| input.set_placeholder(search, window, cx));
            self.draft.update(cx, |input, cx| {
                input.set_placeholder(messages::DRAFT.text(cx), window, cx)
            });
            self.assistant.relocalize(window, cx);
            self.sync_title(window, cx);
        }
        if let (Some(draft), Some((id, ok))) = (
            &mut self.settings.draft,
            cx.global::<Preferences>().completed,
        ) && draft.request == Some(id)
        {
            if ok {
                self.close_preferences(window, cx);
            } else {
                draft.request = None;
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
        let preferences = cx.global::<Preferences>();
        if preferences.owner.is_some()
            || preferences.pending.is_some()
            || preferences.writing.is_some()
            || self.settings.is_open()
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
            || self.replacing()
            || self.mixer.overlay_open()
            || self.adjustments.editing()
        {
            return;
        }
        let settings = preferences.saved;
        self.settings.draft = Some(Draft {
            settings,
            restore: RequestFocus(restore),
            request: None,
        });
        let preferences = cx.global_mut::<Preferences>();
        preferences.owner = Some(window.window_handle().window_id());
        preferences.preview = Some(settings);
        self.settings.trap.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_preferences(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(draft) = self.settings.draft.take() else {
            return false;
        };
        self.settings.connections = None;
        let preferences = cx.global_mut::<Preferences>();
        preferences.owner = None;
        if preferences.preview.take().is_some() {
            Preferences::sync(cx);
        }
        draft.restore.restore(&self.settings.trigger, window, cx);
        cx.notify();
        true
    }

    fn open_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = Preferences::connections(cx);
        let selector = cx.new(|cx| ConnectionSelector::new(service, cx));
        selector.update(cx, |selector, cx| {
            selector.focus(window, cx);
            selector.resolve_viewed_codex(window, cx);
        });
        self.settings.connections = Some(selector);
        cx.notify();
    }

    fn back_from_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.connections = None;
        self.settings.connections_trigger.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn dismiss_preferences(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(view) = self.settings.connections.clone() {
            if !view.update(cx, |selector, cx| selector.dismiss(window, cx)) {
                self.back_from_connections(window, cx);
            }
            true
        } else {
            self.close_preferences(window, cx)
        }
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
        cx.global_mut::<Preferences>().preview = Some(draft.settings);
        Preferences::sync(cx);
        cx.notify();
    }

    pub(crate) fn apply_preferences(&mut self, cx: &mut Context<Self>) {
        if self.settings.connections.is_some() {
            cx.propagate();
            return;
        }
        if let Some(draft) = self
            .settings
            .draft
            .as_mut()
            .filter(|draft| draft.request.is_none())
        {
            draft.request = Some(Preferences::request(draft.settings, cx));
            cx.notify();
        }
    }

    pub(crate) fn quick_theme(&mut self, cx: &mut Context<Self>) {
        let preferences = cx.global::<Preferences>();
        if preferences.owner.is_some() {
            return;
        }
        let mut settings = preferences.displayed();
        settings.theme = if preferences.dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        Preferences::request(settings, cx);
    }

    pub(crate) fn preferences_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let draft = self.settings.draft.as_ref()?;
        let p = theme::palette(cx);
        let saving = draft.request.is_some();
        let preferences = cx.global::<Preferences>();
        let problem = preferences
            .problem
            .as_ref()
            .map(|error| error.label(preferences.writer.path.as_deref(), Locale::get(cx)));
        let connections = self.settings.connections.as_ref();
        if let Some(selector) = connections {
            let title = messages::connections::TITLE.text(cx);
            return Some(
                import_backdrop(p)
                    .id("settings-dialog")
                    .role(Role::Dialog)
                    .test_support()
                    .aria_label(title)
                    .child(
                        import_card(p)
                            .max_h_full()
                            .focus_trap("settings-dialog", &self.settings.trap)
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(selector.clone())
                            .child(
                                row()
                                    .flex_none()
                                    .gap_2()
                                    .justify_end()
                                    .child(
                                        button(
                                            "connections-back",
                                            messages::connections::BACK.text(cx),
                                        )
                                        .tab_stop(true)
                                        .on_click(
                                            cx.listener(|app, _, window, cx| {
                                                app.back_from_connections(window, cx)
                                            }),
                                        ),
                                    )
                                    .child(
                                        button("settings-cancel", messages::import::CLOSE.text(cx))
                                            .tab_stop(true)
                                            .on_click(cx.listener(|app, _, window, cx| {
                                                app.close_preferences(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }
        let (language, languages) = choices(
            [
                (Language::System, m::SYSTEM),
                (Language::Ko, m::KOREAN),
                (Language::En, m::ENGLISH),
            ],
            draft.settings.language,
            cx,
        );
        let (theme, themes) = choices(
            [
                (ThemeMode::Dark, m::DARK),
                (ThemeMode::Light, m::LIGHT),
                (ThemeMode::System, m::SYSTEM),
            ],
            draft.settings.theme,
            cx,
        );
        Some(
            import_backdrop(p)
                .id("settings-dialog")
                .role(Role::Dialog)
                .test_support()
                .aria_label(m::TITLE.text(cx))
                .child(
                    import_card(p)
                        .max_h_full()
                        .key_context("FoilSettings")
                        .focus_trap("settings-dialog", &self.settings.trap)
                        .child(
                            div()
                                .flex_none()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m::TITLE.text(cx)),
                        )
                        .child(
                            column()
                                .id("settings-body")
                                .min_h_0()
                                .overflow_y_scroll()
                                .gap_2()
                                .p_1()
                                .child(choice_row(
                                    "settings-language",
                                    m::LANGUAGE.text(cx),
                                    language.to_owned(),
                                    languages,
                                    saving,
                                    choose_language,
                                    cx,
                                ))
                                .child(choice_row(
                                    "settings-theme",
                                    m::THEME.text(cx),
                                    theme.to_owned(),
                                    themes,
                                    saving,
                                    choose_theme,
                                    cx,
                                ))
                                .child(
                                    button(
                                        "settings-connections",
                                        messages::connections::OPEN.text(cx),
                                    )
                                    .track_focus(&self.settings.connections_trigger)
                                    .disabled(saving)
                                    .on_click(cx.listener(
                                        |app, _, window, cx| app.open_connections(window, cx),
                                    )),
                                )
                                .when_some(problem, |body, text| {
                                    body.child(
                                        div()
                                            .id("settings-problem")
                                            .role(Role::Alert)
                                            .test_support()
                                            .aria_label(text.clone())
                                            .text_color(p.secondary)
                                            .child(text),
                                    )
                                }),
                        )
                        .child(
                            row()
                                .flex_none()
                                .gap_2()
                                .justify_end()
                                .child(
                                    button(
                                        "settings-cancel",
                                        if saving {
                                            messages::import::CLOSE
                                        } else {
                                            m::CANCEL
                                        }
                                        .text(cx),
                                    )
                                    .tab_stop(true)
                                    .on_click(cx.listener(
                                        |app, _, window, cx| {
                                            app.close_preferences(window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        "settings-apply",
                                        if saving { m::SAVING } else { m::APPLY }.text(cx),
                                    )
                                    .primary()
                                    .tab_stop(true)
                                    .disabled(saving)
                                    .on_click(
                                        cx.listener(|app, _, _, cx| app.apply_preferences(cx)),
                                    ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
