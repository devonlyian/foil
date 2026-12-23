use std::{fs::File, io, io::Read as _, path::Path, sync::Arc};

use foil_registry::packs::{Base, Colors, MAX_ARCHIVE_BYTES, Pack, PackError, PackStore, Stored};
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
    messages::{Locale, Notice, extensions as m, misplaced_argument, preferences::CANCEL},
    theme::{self, Palette, palette},
};

#[derive(Debug)]
pub(crate) enum PackProblem {
    Pack(PackError),
    Placeholders { file: String, key: String },
    Contrast { file: String, token: &'static str },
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

struct Candidate {
    file_name: String,
    pack: Pack,
    archive: Vec<u8>,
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
    let pack = Pack::read(&archive).map_err(PackProblem::Pack)?;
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
    Ok(Candidate {
        file_name: path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        pack,
        archive,
    })
}

enum Change {
    Install(Arc<Candidate>),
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
    candidate: Option<Arc<Candidate>>,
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
            candidate: None,
            problem: None,
            choosing: None,
            writing: false,
        }
    }

    /// Returns whether there was a pending installation to leave.
    pub(super) fn cancel(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if self.writing || self.candidate.take().is_none() {
            return false;
        }
        self.problem = None;
        self.install_focus.focus(window, cx);
        true
    }
}

impl Preferences {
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
        page.install_focus.focus(window, cx);
        self.settings.subpage = Some(Subpage::Extensions(page));
        cx.notify();
    }

    fn choose_extension(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.extensions_page() else {
            return;
        };
        if page.choosing.is_some() || page.writing {
            return;
        }
        page.problem = None;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(m::PICKER.text(cx).into()),
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let chosen = match paths.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                Ok(Err(error)) => Err(PackProblem::Picker(format!("{error:#}"))),
                Err(error) => Err(PackProblem::Picker(error.to_string())),
            };
            let result = match chosen {
                Ok(Some(path)) => Some(
                    cx.background_spawn(async move { read_candidate(&path) })
                        .await,
                ),
                Ok(None) => None,
                Err(problem) => Some(Err(problem)),
            };
            view.update_in(cx, |app, window, cx| {
                let Some(page) = app.extensions_page() else {
                    return;
                };
                page.choosing = None;
                match result {
                    Some(Ok(candidate)) => {
                        page.candidate = Some(Arc::new(candidate));
                        page.confirm_focus.focus(window, cx);
                    }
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

    fn change_extensions(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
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
        let packs = &cx.global::<Preferences>().packs;
        let busy = page.choosing.is_some() || page.writing;
        let problem = page
            .problem
            .as_ref()
            .or(packs.problem.as_ref())
            .map(|problem| SharedString::from(m::problem(locale, problem)));
        let decision = page
            .candidate
            .as_ref()
            .map(|candidate| self.extension_decision(page, candidate, busy, cx));
        let body = match &page.candidate {
            Some(candidate) => self.extension_details(candidate, p, cx),
            None => {
                let rows: Vec<_> = packs
                    .installed
                    .iter()
                    .map(|stored| self.extension_row(stored, busy, p, cx))
                    .collect();
                column()
                    .gap_3()
                    .child(
                        row().child(
                            button("extensions-install", m::INSTALL_FROM_FILE.text(cx))
                                .outline()
                                .track_focus(&page.install_focus)
                                .disabled(busy)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.choose_extension(window, cx)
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
        };
        let details = column()
            .id("extensions-page")
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_1()
            .overflow_y_scroll()
            .when_some(problem, |column, text| {
                column.child(
                    div()
                        .id("extensions-problem")
                        .role(Role::Alert)
                        .test_support()
                        .aria_label(text.clone())
                        .child(text),
                )
            })
            .children(pack_notice(p, cx))
            .child(body);
        column()
            .size_full()
            .child(details)
            .when_some(decision, |page, decision| page.child(decision))
    }

    /// Stays below the scrolling details, so the choice is always in view.
    fn extension_decision(
        &self,
        page: &ExtensionsPage,
        candidate: &Arc<Candidate>,
        busy: bool,
        cx: &Context<Self>,
    ) -> Div {
        let candidate = candidate.clone();
        row()
            .flex_none()
            .px_1()
            .pt_3()
            .gap_3()
            .justify_end()
            .child(
                button("extensions-cancel", CANCEL.text(cx))
                    .outline()
                    .tab_stop(true)
                    .disabled(busy)
                    .on_click(cx.listener(|app, _, window, cx| {
                        if let Some(page) = app.extensions_page() {
                            page.cancel(window, cx);
                            cx.notify();
                        }
                    })),
            )
            .child(
                button("extensions-confirm", m::INSTALL.text(cx))
                    .primary()
                    .track_focus(&page.confirm_focus)
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.change_extensions(Change::Install(candidate.clone()), window, cx)
                    })),
            )
    }

    fn extension_details(&self, candidate: &Candidate, p: Palette, cx: &Context<Self>) -> Div {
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
