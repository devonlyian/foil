pub(crate) mod rules;
mod tools;

use std::{fs::File, io, io::Read as _, path::Path, sync::Arc};

use foil_extensions::{Revision, store::ToolRecord};
use foil_registry::packs::{
    Base, Colors, MAX_ARCHIVE_BYTES, Pack, PackError, PackStore, Stored,
    tools::{Package, PackageError, ToolId},
};
use gpui_kit::{
    component::{Disableable as _, button::ButtonVariants as _},
    prelude::*,
    *,
};

use super::{
    Language, PackLanguage, Preferences, Subpage, panel::settings_group, settings_readout,
};
use crate::{
    arrange::{FoilApp, button, column, row},
    extensions::lifecycle::ToolCandidate,
    messages::{Locale, Notice, extensions as m, misplaced_argument, preferences::CANCEL},
    theme::{self, Palette, palette},
};

pub(crate) enum PackProblem {
    Pack(PackError),
    /// An extension tool that can't be read, added or confirmed.
    Tool(Notice),
    Placeholders {
        file: String,
        key: String,
    },
    Contrast {
        file: String,
        token: &'static str,
    },
    Read(io::Error),
    List(io::Error),
    Write(io::Error),
    NoFolder,
    Picker(String),
}

/// The installed packs, as last read from disk.
#[derive(Default)]
pub(super) struct Packs {
    store: Option<PackStore>,
    installed: Vec<Stored>,
    problem: Option<PackProblem>,
}

impl Packs {
    pub(super) fn load(store: Option<PackStore>) -> Self {
        let (installed, problem) = match store.as_ref().map(PackStore::list) {
            Some(Ok(installed)) => (installed, None),
            Some(Err(error)) => (Vec::new(), Some(PackProblem::List(error))),
            None => (Vec::new(), None),
        };
        Self {
            store,
            installed,
            problem,
        }
    }

    fn readable(&self) -> impl Iterator<Item = &Pack> {
        self.installed
            .iter()
            .filter_map(|stored| stored.pack.as_ref().ok())
    }

    fn find(&self, id: &str) -> Option<&Pack> {
        self.readable().find(|pack| pack.id == id)
    }

    pub(super) fn locale(&self, choice: &PackLanguage) -> Option<Locale> {
        Locale::from_pack(self.find(&choice.pack)?, &choice.locale)
    }

    /// The colors of `publisher.name/theme` if it can be shown in this family.
    pub(super) fn colors(&self, id: &str, dark: bool) -> Option<Colors> {
        self.themes(dark)
            .find(|(theme, ..)| theme == id)
            .map(|(_, _, colors)| colors)
    }

    /// Installed themes of one family as ID, label and colors.
    pub(super) fn themes(&self, dark: bool) -> impl Iterator<Item = (String, String, Colors)> {
        self.readable().flat_map(move |pack| {
            pack.themes
                .iter()
                .filter(move |theme| (theme.base == Base::Dark) == dark)
                // An app update can change the palette that an installed theme builds on.
                .filter(move |theme| theme::unreadable(dark, &theme.colors).is_none())
                .map(|theme| {
                    (
                        format!("{}/{}", pack.id, theme.id),
                        format!("{} · {}", theme.label, pack.name),
                        theme.colors,
                    )
                })
        })
    }

    pub(super) fn languages(&self) -> impl Iterator<Item = (Language, String)> {
        self.readable().flat_map(|pack| {
            pack.languages.iter().map(|language| {
                (
                    Language::Pack(PackLanguage {
                        pack: pack.id.clone(),
                        locale: language.locale.clone(),
                    }),
                    format!("{} · {}", language.locale, pack.name),
                )
            })
        })
    }

    /// The name of a pack for the user, or its ID when it can't be read.
    pub(super) fn name(&self, id: &str) -> String {
        self.find(id).map_or(id, |pack| &pack.name).to_owned()
    }
}

/// A chosen extension that waits for the user's decision.
enum Candidate {
    Resource(Arc<ResourceCandidate>),
    Tool(ToolCandidate),
}

struct ResourceCandidate {
    file_name: String,
    pack: Pack,
    archive: Vec<u8>,
}

struct Pending {
    candidate: Candidate,
    /// The rules the shown details were made from.
    policy: Option<Revision>,
    /// Whether the user separately accepted what `policy` allows without asking.
    acknowledged: bool,
}

/// What the picker was opened for.
enum Choice {
    /// A `.foil-ext` file; with an ID, a new version of that tool.
    File(Option<ToolId>),
    Folder,
}

impl Choice {
    /// Blocks on disk.
    fn read(&self, path: &Path) -> Result<Candidate, PackProblem> {
        match self {
            Self::Folder => ToolCandidate::folder(path)
                .map(Candidate::Tool)
                .map_err(PackProblem::Tool),
            Self::File(None) => read_candidate(path),
            Self::File(Some(id)) => match read_candidate(path)? {
                Candidate::Tool(candidate) if candidate.package.id() == id => {
                    Ok(Candidate::Tool(candidate))
                }
                _ => Err(PackProblem::Tool(m::DIFFERENT_ID.into())),
            },
        }
    }
}

fn read_candidate(path: &Path) -> Result<Candidate, PackProblem> {
    let file = File::open(path).map_err(PackProblem::Read)?;
    if !file.metadata().map_err(PackProblem::Read)?.is_file() {
        return Err(PackProblem::Pack(PackError::Archive));
    }
    let mut archive = Vec::new();
    file.take(MAX_ARCHIVE_BYTES as u64 + 1)
        .read_to_end(&mut archive)
        .map_err(PackProblem::Read)?;
    let file_name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let pack = match Package::read(&archive) {
        Ok(Package::Resource(pack)) => pack,
        Ok(Package::Tool(_)) => {
            return ToolRecord::new(&file_name, archive)
                .map(|record| Candidate::Tool(ToolCandidate::archive(record)))
                .map_err(|error| PackProblem::Tool(Notice::detail(m::INVALID_TOOL, error)));
        }
        Err(PackageError::Pack(error)) => return Err(PackProblem::Pack(error)),
        Err(PackageError::Content) => return Err(PackProblem::Tool(m::TOOL_CONTENT.into())),
    };
    for language in &pack.languages {
        if let Some(key) = misplaced_argument(language) {
            return Err(PackProblem::Placeholders {
                file: language.path.clone(),
                key,
            });
        }
    }
    for item in &pack.themes {
        if let Some(token) = theme::unreadable(item.base == Base::Dark, &item.colors) {
            return Err(PackProblem::Contrast {
                file: item.path.clone(),
                token,
            });
        }
    }
    Ok(Candidate::Resource(Arc::new(ResourceCandidate {
        file_name,
        pack,
        archive,
    })))
}

enum Change {
    Install(Arc<ResourceCandidate>),
    Remove(String),
}

impl Change {
    fn write(&self, store: &PackStore) -> io::Result<()> {
        match self {
            Self::Install(candidate) => store.install(&candidate.pack, &candidate.archive),
            Self::Remove(id) => store.remove(id),
        }
    }
}

pub(super) struct ExtensionsPage {
    install_focus: FocusHandle,
    confirm_focus: FocusHandle,
    cancel_focus: FocusHandle,
    /// The button that opens the permission rules.
    rules_focus: FocusHandle,
    pub(super) rules: Option<rules::Editor>,
    candidate: Option<Pending>,
    problem: Option<PackProblem>,
    /// Choosing or checking a file. Dropping it abandons the choice.
    choosing: Option<Task<()>>,
    /// A change on disk always finishes, even after the page closes.
    writing: bool,
}

impl ExtensionsPage {
    fn new(cx: &mut Context<FoilApp>) -> Self {
        Self {
            install_focus: cx.focus_handle().tab_stop(true),
            confirm_focus: cx.focus_handle().tab_stop(true),
            cancel_focus: cx.focus_handle().tab_stop(true),
            rules_focus: cx.focus_handle().tab_stop(true),
            rules: None,
            candidate: None,
            problem: None,
            choosing: None,
            writing: false,
        }
    }

    /// Returns whether there was a pending installation or the rules to leave.
    pub(super) fn cancel(
        &mut self,
        extensions: &mut crate::extensions::ExtensionState,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if self.writing {
            return false;
        }
        if self.rules.take().is_some() {
            self.rules_focus.focus(window, cx);
            return true;
        }
        let Some(pending) = self.candidate.take() else {
            return false;
        };
        if let Candidate::Tool(tool) = &pending.candidate {
            extensions.reject_folder_update(tool);
        }
        self.problem = None;
        self.install_focus.focus(window, cx);
        true
    }
}

impl Preferences {
    /// Whether an installed pack, damaged or not, uses `id`.
    pub(crate) fn has_resource(id: &str, cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|preferences| {
            preferences
                .packs
                .installed
                .iter()
                .any(|stored| stored.id == id)
        })
    }

    /// Reads the installed packs. Blocks on disk.
    pub(crate) fn with_packs(mut self, dir: Option<std::path::PathBuf>) -> Self {
        self.packs = Packs::load(dir.map(PackStore::new));
        self
    }

    fn packs_changed(packs: Packs, cx: &mut App) {
        cx.global_mut::<Self>().packs = packs;
        Self::sync(cx);
    }

    /// Explains a chosen pack that can't be shown. The saved choice stays as it is.
    pub(crate) fn pack_notice(cx: &App) -> Option<Notice> {
        let preferences = cx.global::<Self>();
        let settings = preferences.displayed();
        let language = match &settings.language {
            Language::Pack(choice) if preferences.packs.locale(choice).is_none() => {
                Some(preferences.packs.name(&choice.pack))
            }
            _ => None,
        };
        let dark = preferences.dark();
        let theme = settings
            .slot(dark)
            .filter(|id| preferences.packs.colors(id, dark).is_none())
            .map(|id| {
                let pack = id.split_once('/').map_or(id, |(pack, _)| pack);
                preferences.packs.name(pack)
            });
        if language.is_none() && theme.is_none() {
            return None;
        }
        Some(Notice::formatted(move |locale| {
            [
                language
                    .as_ref()
                    .map(|name| m::language_fallback(locale, name)),
                theme.as_ref().map(|name| m::theme_fallback(locale, name)),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
        }))
    }
}

pub(super) fn pack_notice(p: Palette, cx: &App) -> Option<impl IntoElement + use<>> {
    let text = Preferences::pack_notice(cx)?.render(cx);
    Some(
        div()
            .id("settings-pack-notice")
            .role(Role::Status)
            .test_support()
            .aria_label(text.clone())
            .text_color(p.secondary)
            .child(text),
    )
}

impl FoilApp {
    /// Says at startup that a chosen pack is missing, without opening Settings.
    pub(crate) fn report_missing_pack(&mut self, cx: &mut Context<Self>) {
        if let Some(notice) = Preferences::pack_notice(cx) {
            self.document.status = Some(notice);
            cx.notify();
        }
    }

    fn extensions_page(&mut self) -> Option<&mut ExtensionsPage> {
        match &mut self.settings.subpage {
            Some(Subpage::Extensions(page)) => Some(page),
            _ => None,
        }
    }

    pub(super) fn open_extensions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = ExtensionsPage::new(cx);
        let safe_mode = self.extensions.safe_mode;
        if safe_mode {
            self.settings.trap.focus(window, cx);
        } else {
            page.install_focus.focus(window, cx);
        }
        self.settings.subpage = Some(Subpage::Extensions(Box::new(page)));
        if safe_mode {
            self.load_recovery(window, cx);
        }
        cx.notify();
    }

    fn choose_extension(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.extensions_page() else {
            return;
        };
        if page.choosing.is_some() || page.writing {
            return;
        }
        page.problem = None;
        let folder = matches!(choice, Choice::Folder);
        let prompt = if folder { m::FOLDER_PICKER } else { m::PICKER };
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some(prompt.text(cx).into()),
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let chosen = match paths.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                Ok(Err(error)) => Err(PackProblem::Picker(format!("{error:#}"))),
                Err(error) => Err(PackProblem::Picker(error.to_string())),
            };
            let result = match chosen {
                Ok(Some(path)) => {
                    Some(cx.background_spawn(async move { choice.read(&path) }).await)
                }
                Ok(None) => None,
                Err(problem) => Some(Err(problem)),
            };
            view.update_in(cx, |app, window, cx| {
                let Some(page) = app.extensions_page() else {
                    return;
                };
                page.choosing = None;
                match result {
                    Some(Ok(candidate)) => app.present_extension(candidate, window, cx),
                    Some(Err(problem)) => page.problem = Some(problem),
                    None => {}
                }
                cx.notify();
            })
            .ok(); // The window closed.
        });
        if let Some(page) = self.extensions_page() {
            page.choosing = Some(task);
        }
        cx.notify();
    }

    /// Shows a chosen extension for the user to decide on, unless its ID is taken.
    fn present_extension(
        &mut self,
        candidate: Candidate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let taken = self.extension_id_taken(&candidate, cx);
        let policy = self.extensions.policy_revision;
        let Some(page) = self.extensions_page() else {
            return;
        };
        if taken {
            page.problem = Some(PackProblem::Tool(m::ID_IN_USE.into()));
        } else {
            // A tool asks for consent, so Cancel is where the keyboard starts.
            match candidate {
                Candidate::Resource(_) => page.confirm_focus.focus(window, cx),
                Candidate::Tool(_) => page.cancel_focus.focus(window, cx),
            }
            page.problem = None;
            page.candidate = Some(Pending {
                candidate,
                policy,
                acknowledged: false,
            });
        }
        cx.notify();
    }

    fn change_extensions(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        if let Change::Install(candidate) = &change
            && let Some(id) = candidate.pack.id.parse::<ToolId>().ok()
            && (self.extensions.records.contains_key(&id)
                || self.extensions.catalog.get(&id).is_some())
        {
            if let Some(page) = self.extensions_page() {
                page.problem = Some(PackProblem::Tool(m::ID_IN_USE.into()));
                cx.notify();
            }
            return;
        }
        let store = cx.global::<Preferences>().packs.store.clone();
        let Some(page) = self.extensions_page() else {
            return;
        };
        if page.choosing.is_some() || page.writing {
            return;
        }
        let Some(store) = store else {
            page.problem = Some(PackProblem::NoFolder);
            cx.notify();
            return;
        };
        page.writing = true;
        page.problem = None;
        let window = window.window_handle();
        let write = cx.background_spawn(async move {
            let result = change.write(&store);
            // Read back even after a failure: the folder decides what is installed.
            (result, Packs::load(Some(store)))
        });
        cx.spawn(async move |view, cx| {
            let (result, packs) = write.await;
            cx.update(|cx| Preferences::packs_changed(packs, cx));
            window
                .update(cx, |_, window, cx| {
                    view.update(cx, |app, cx| {
                        let Some(page) = app.extensions_page() else {
                            return;
                        };
                        page.writing = false;
                        match result {
                            // The button that started this is gone.
                            Ok(()) => {
                                page.candidate = None;
                                page.install_focus.focus(window, cx);
                            }
                            Err(error) => page.problem = Some(PackProblem::Write(error)),
                        }
                        cx.notify();
                    })
                    .ok(); // The view closed; the change is on disk.
                })
                .ok(); // The window closed; the change is on disk.
        })
        .detach();
        cx.notify();
    }

    pub(super) fn extensions_content(
        &self,
        page: &ExtensionsPage,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = palette(cx);
        let locale = Locale::get(cx);
        let rules = page
            .rules
            .as_ref()
            .map(|editor| self.extension_rules(editor, cx));
        let busy = page.choosing.is_some() || page.writing;
        let problem = page
            .problem
            .as_ref()
            .or(cx.global::<Preferences>().packs.problem.as_ref())
            .map(|problem| SharedString::from(m::problem(locale, problem)));
        let pending = page.candidate.as_ref().filter(|_| rules.is_none());
        let decision = pending.map(|pending| self.extension_decision(page, pending, busy, cx));
        let body = if let Some(rules) = rules {
            rules
        } else if let Some(pending) = pending {
            match &pending.candidate {
                Candidate::Resource(candidate) => self.extension_details(candidate, p, cx),
                Candidate::Tool(candidate) => self.tool_details(candidate, p, cx),
            }
            .into_any_element()
        } else if self.extensions.safe_mode {
            self.recovery_list(busy, p, cx).into_any_element()
        } else {
            self.extension_list(page, busy, p, cx).into_any_element()
        };
        let notices = [
            (
                "extensions-status",
                self.extension_store_status()
                    .map(|status| status.in_locale(locale).into()),
            ),
            (
                "extensions-notice",
                self.extensions
                    .notice
                    .as_ref()
                    .map(|notice| notice.in_locale(locale)),
            ),
            (
                "extensions-policy-problem",
                self.extensions
                    .policy_error
                    .as_ref()
                    .map(|notice| notice.in_locale(locale)),
            ),
            ("extensions-problem", problem),
        ];
        let details = column()
            .id("extensions-page")
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_1()
            .overflow_y_scroll()
            .children(notices.into_iter().filter_map(|(id, text)| {
                let text: SharedString = text?;
                Some(
                    div()
                        .id(id)
                        .role(if id == "extensions-status" {
                            Role::Status
                        } else {
                            Role::Alert
                        })
                        .test_support()
                        .aria_label(text.clone())
                        .child(text),
                )
            }))
            .children(pack_notice(p, cx))
            .child(body);
        column()
            .size_full()
            .child(details)
            .when_some(decision, |page, decision| page.child(decision))
    }

    fn extension_list(
        &self,
        page: &ExtensionsPage,
        busy: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let packs = &cx.global::<Preferences>().packs;
        let mut rows: Vec<AnyElement> = packs
            .installed
            .iter()
            .map(|stored| self.extension_row(stored, busy, p, cx).into_any_element())
            .collect();
        rows.extend(self.tool_rows(busy, p, cx));
        column()
            .gap_3()
            .child(
                row()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        button("extensions-install", m::INSTALL_FROM_FILE.text(cx))
                            .outline()
                            .track_focus(&page.install_focus)
                            .disabled(busy)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.choose_extension(Choice::File(None), window, cx)
                            })),
                    )
                    .child(
                        button("extensions-open-folder", m::OPEN_FOLDER.text(cx))
                            .outline()
                            .tab_stop(true)
                            .disabled(busy || !self.extensions.available())
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.choose_extension(Choice::Folder, window, cx)
                            })),
                    )
                    .child(
                        button("extensions-permissions-open", m::PERMISSION_RULES.text(cx))
                            .outline()
                            .track_focus(&page.rules_focus)
                            .disabled(busy || self.extensions.policy_store.is_none())
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.open_extension_rules(window, cx)
                            })),
                    ),
            )
            .when(rows.is_empty(), |column| {
                column.child(div().text_color(p.secondary).child(m::EMPTY.text(cx)))
            })
            .when(packs.readable().next().is_some(), |column| {
                let hint = m::WHERE_TO_CHOOSE.text(cx);
                column.child(div().text_color(p.secondary).child(hint))
            })
            .children(rows)
    }

    /// Stays below the scrolling details, so the choice is always in view.
    fn extension_decision(
        &self,
        page: &ExtensionsPage,
        pending: &Pending,
        busy: bool,
        cx: &Context<Self>,
    ) -> Div {
        let (label, blocked) = match &pending.candidate {
            Candidate::Resource(_) => (m::INSTALL, false),
            Candidate::Tool(candidate) => self.tool_decision(pending, candidate),
        };
        let consent = match &pending.candidate {
            Candidate::Resource(_) => None,
            Candidate::Tool(candidate) => self.tool_consent(pending, candidate, busy, cx),
        };
        column()
            .flex_none()
            .px_1()
            .pt_3()
            .gap_3()
            .children(consent)
            .child(
                row()
                    .gap_3()
                    .justify_end()
                    .child(
                        button("extensions-cancel", CANCEL.text(cx))
                            .outline()
                            .track_focus(&page.cancel_focus)
                            .disabled(busy)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.dismiss_preferences(window, cx);
                            })),
                    )
                    .child(
                        button("extensions-confirm", label.text(cx))
                            .primary()
                            .track_focus(&page.confirm_focus)
                            .disabled(busy || blocked)
                            .on_click(
                                cx.listener(|app, _, window, cx| app.confirm_extension(window, cx)),
                            ),
                    ),
            )
    }

    fn confirm_extension(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let resource = match self
            .extensions_page()
            .and_then(|page| page.candidate.as_ref())
        {
            Some(Pending {
                candidate: Candidate::Resource(candidate),
                ..
            }) => Some(candidate.clone()),
            Some(_) => None,
            None => return,
        };
        match resource {
            Some(candidate) => self.change_extensions(Change::Install(candidate), window, cx),
            None => self.confirm_extension_tool(window, cx),
        }
    }

    fn extension_details(
        &self,
        candidate: &ResourceCandidate,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let locale = Locale::get(cx);
        let pack = &candidate.pack;
        let replaced = cx
            .global::<Preferences>()
            .packs
            .installed
            .iter()
            .find(|stored| stored.id == pack.id)
            .map(|stored| {
                stored.pack.as_ref().map_or_else(
                    |error| m::pack_error(locale, error),
                    |old| m::replaces(locale, &old.version),
                )
            });
        settings_group(p).children(
            [
                ("extensions-file", m::FILE, candidate.file_name.clone()),
                ("extensions-name", m::NAME, pack.name.clone()),
                ("extensions-id", m::ID, pack.id.clone()),
                ("extensions-version", m::VERSION, pack.version.clone()),
                (
                    "extensions-source",
                    m::SOURCE,
                    m::NOT_VERIFIED.in_locale(locale).to_owned(),
                ),
                (
                    "extensions-contents",
                    m::CONTENTS,
                    m::contents(locale, pack.languages.len(), pack.themes.len()),
                ),
                (
                    "extensions-permissions",
                    m::PERMISSIONS,
                    m::NO_PERMISSIONS.in_locale(locale).to_owned(),
                ),
            ]
            .into_iter()
            .chain(replaced.map(|text| ("extensions-replaces", m::REPLACES, text)))
            .map(|(id, label, value)| settings_readout(id, label.in_locale(locale), value, p)),
        )
    }

    fn extension_row(
        &self,
        stored: &Stored,
        busy: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let locale = Locale::get(cx);
        let (name, detail) = match &stored.pack {
            Ok(pack) => (
                pack.name.clone(),
                format!(
                    "{} · {} · {}",
                    pack.id,
                    pack.version,
                    m::contents(locale, pack.languages.len(), pack.themes.len())
                ),
            ),
            Err(error) => (stored.id.clone(), m::pack_error(locale, error)),
        };
        let summary = SharedString::from(format!("{name} · {detail}"));
        let remove = m::REMOVE.in_locale(locale);
        let id = stored.id.clone();
        settings_group(p)
            .id(SharedString::from(format!("extension-{id}")))
            .role(Role::ListItem)
            .aria_label(summary)
            .test_support()
            .child(
                row()
                    .gap_3()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                            .child(div().text_color(p.secondary).child(detail)),
                    )
                    .child(
                        button(SharedString::from(format!("extension-remove-{id}")), remove)
                            .outline()
                            .tab_stop(true)
                            .accessibility_label(format!("{remove}: {name}"))
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.change_extensions(Change::Remove(id.clone()), window, cx)
                            })),
                    ),
            )
    }
}
