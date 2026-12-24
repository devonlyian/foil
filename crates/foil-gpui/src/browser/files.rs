use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use foil_audio::{PlaybackState, PreviewPhase};
use foil_project::{
    session::{SourceInfo, midi::smf::is_midi_path},
    time::{TICKS_PER_SECOND, Time},
};
use gpui_kit::{
    component::{
        Disableable, IconName, Selectable, Sizable,
        scroll::ScrollableElement,
        slider::{Slider, SliderEvent, SliderState},
    },
    prelude::*,
    *,
};

use super::{
    BrowserTab, FirstFile, LastFile, NextFile, OpenFile, PlaceFile, PreviousFile, StudioIcon,
    browser_bar, browser_detail, browser_icon_button, browser_info, browser_row, browser_tree_item,
};
use crate::{
    arrange::{FoilApp, button, column, row},
    layout::{BROWSER_INFO_HEIGHT, BROWSER_INSET, BROWSER_WAV_INFO_HEIGHT, Side},
    messages::{self as m, Locale, Notice, browser as copy, display_path, notice},
    theme::{BAR_CAPTION_SIZE, MONO, palette, unit},
};

fn status_label(
    id: &'static str,
    text: impl Into<SharedString>,
    color: Hsla,
) -> impl IntoElement + Styled {
    use gpui_kit::base::TestSupportExt as _;
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(text.clone())
        .text_color(color)
        .child(text)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Directory,
    Wav,
    Midi,
}

struct FileRow {
    path: Arc<Path>,
    name: SharedString,
    title: SharedString,
    kind: Kind,
    depth: usize,
    location: Option<Location>,
}

#[derive(Clone, Copy)]
enum Location {
    Desktop,
    Documents,
    Music,
    Chosen,
}

impl Location {
    const fn label(self) -> Option<m::Message> {
        match self {
            Self::Desktop => Some(copy::DESKTOP),
            Self::Documents => Some(copy::DOCUMENTS),
            Self::Music => Some(copy::MUSIC),
            Self::Chosen => None,
        }
    }
}

impl FileRow {
    fn directory(path: PathBuf, location: Location) -> Self {
        let name = path.file_name().map_or_else(
            || path.to_string_lossy().into_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let title = display_path(&path).to_string().into();
        Self {
            path: Arc::from(path.into_boxed_path()),
            name: name.into(),
            title,
            kind: Kind::Directory,
            depth: 0,
            location: Some(location),
        }
    }

    fn label(&self, cx: &App) -> SharedString {
        self.location
            .and_then(Location::label)
            .map_or_else(|| self.name.clone(), |label| label.text(cx).into())
    }

    fn icon(&self) -> StudioIcon {
        match self.kind {
            Kind::Directory => StudioIcon::Folder,
            Kind::Wav => StudioIcon::Speaker,
            Kind::Midi => StudioIcon::Midi,
        }
    }
}

struct Scan {
    root: PathBuf,
    rows: Vec<FileRow>,
}

type ScanError = (PathBuf, io::Error);

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Folder scan canceled")
}

pub(crate) fn check_local_file(path: &Path) -> io::Result<()> {
    if !path.symlink_metadata()?.is_file() || path.canonicalize()? != path {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The browser file is not a regular local file",
        ));
    }
    Ok(())
}

fn read_children(
    path: &Path,
    cancel: &AtomicBool,
) -> Result<Vec<(PathBuf, String, Kind)>, ScanError> {
    let scan = || {
        if !path.symlink_metadata()?.is_dir() || path.canonicalize()? != path {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The browser folder is not a regular directory",
            ));
        }
        let mut children = Vec::new();
        for entry in path.read_dir()? {
            if cancel.load(Relaxed) {
                return Err(cancelled());
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let ty = match entry.file_type() {
                Ok(ty) => ty,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let entry_path = entry.path();
            let kind = if ty.is_dir() {
                Kind::Directory
            } else if ty.is_file() && is_midi_path(&entry_path) {
                Kind::Midi
            } else if ty.is_file()
                && entry_path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
            {
                Kind::Wav
            } else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            children.push((entry_path, name, kind));
        }
        children.sort_unstable_by(|(a, an, ak), (b, bn, bk)| {
            (*ak != Kind::Directory, an, a).cmp(&(*bk != Kind::Directory, bn, b))
        });
        Ok(children)
    };
    scan().map_err(|error| (path.to_path_buf(), error))
}

fn scan_files(
    root: PathBuf,
    scope: Option<PathBuf>,
    expanded: &BTreeSet<PathBuf>,
    query: &str,
    cancel: &AtomicBool,
) -> Result<Scan, ScanError> {
    if cancel.load(Relaxed) {
        return Err((root, cancelled()));
    }
    let directory = root.symlink_metadata().and_then(|meta| {
        if meta.is_dir() {
            root.canonicalize()
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a folder, not a symbolic link",
            ))
        }
    });
    let root = directory.map_err(|error| (root, error))?;
    let searching = !query.is_empty();
    let top = if searching {
        scope
            .as_deref()
            .filter(|path| path.starts_with(&root))
            .unwrap_or(&root)
    } else {
        &root
    };
    let children = read_children(top, cancel)?;
    let mut pending: Vec<_> = children.into_iter().rev().map(|entry| (entry, 0)).collect();
    let mut rows = Vec::new();
    while let Some(((path, name, kind), depth)) = pending.pop() {
        if cancel.load(Relaxed) {
            return Err((path, cancelled()));
        }
        if kind == Kind::Directory && (searching || expanded.contains(&path)) {
            match read_children(&path, cancel) {
                Ok(children) => {
                    pending.extend(children.into_iter().rev().map(|entry| (entry, depth + 1)))
                }
                Err((_, error)) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        }
        let name = if searching {
            if kind == Kind::Directory || !name.to_lowercase().contains(query) {
                continue;
            }
            path.strip_prefix(top).map_or_else(
                |_| name.into(),
                |relative| relative.to_string_lossy().into_owned().into(),
            )
        } else {
            name.into()
        };
        let title = display_path(&path).to_string().into();
        rows.push(FileRow {
            path: Arc::from(path.into_boxed_path()),
            name,
            title,
            depth: if searching { 1 } else { depth + 1 },
            kind,
            location: None,
        });
    }
    Ok(Scan { root, rows })
}

#[derive(Default)]
struct Job {
    generation: u64,
    cancel: Option<Arc<AtomicBool>>,
    task: Option<Task<()>>,
}

impl Job {
    fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Relaxed);
        }
        self.task = None;
    }

    fn start(&mut self) -> (u64, Arc<AtomicBool>) {
        self.cancel();
        self.generation += 1;
        let cancel = Arc::default();
        self.cancel = Some(Arc::clone(&cancel));
        (self.generation, cancel)
    }

    fn current(&self, generation: u64) -> bool {
        self.generation == generation && self.cancel.is_some()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(super) struct Files {
    locations: Vec<FileRow>,
    active_location: Option<usize>,
    root: Option<PathBuf>,
    scope: Option<PathBuf>,
    expanded: BTreeSet<PathBuf>,
    rows: Vec<FileRow>,
    selected: Option<Arc<Path>>,
    selected_ix: Option<usize>,
    visible: bool,
    focus: FocusHandle,
    choose_folder_focus: FocusHandle,
    scan: Job,
    probe: Job,
    picker: Job,
    scan_error: Option<Notice>,
    source: Option<Result<SourceInfo, Notice>>,
    start_when_checked: Option<u64>,
    preview_error: Option<Notice>,
    looping: bool,
    at: Time,
    gain_db: f32,
    scrubbing: bool,
    cursor: Entity<SliderState>,
    level: Entity<SliderState>,
    _subscriptions: [Subscription; 2],
}

impl Files {
    pub(super) fn new(window: &Window, cx: &mut Context<FoilApp>) -> Self {
        let cursor = cx.new(|_| SliderState::new().max(1.).step(0.01));
        let level = cx.new(|_| {
            SliderState::new()
                .min(-60.)
                .max(6.)
                .step(0.5)
                .default_value(0.)
        });
        let subscriptions = [
            cx.subscribe_in(&cursor, window, |app, _, event, window, cx| match event {
                SliderEvent::Change(_) => app.browser.files.scrubbing = true,
                SliderEvent::Release(value) => {
                    app.browser.files.scrubbing = false;
                    let at = Time::from_ticks(
                        (f64::from(value.start()) * TICKS_PER_SECOND as f64).round() as u64,
                    );
                    app.seek_browser_file(at, window, cx);
                }
            }),
            cx.subscribe_in(&level, window, |app, _, event, _, cx| {
                if let SliderEvent::Change(value) = event {
                    app.browser.files.gain_db = value.start();
                    app.apply_browser_preview_settings(cx);
                }
            }),
        ];
        let mut locations: Vec<FileRow> = Vec::new();
        for (path, location) in [
            (dirs::desktop_dir(), Location::Desktop),
            (dirs::document_dir(), Location::Documents),
            (dirs::audio_dir(), Location::Music),
        ] {
            if let Some(path) = path
                && !locations.iter().any(|row| *row.path == path)
            {
                locations.push(FileRow::directory(path, location));
            }
        }
        Self {
            locations,
            active_location: None,
            root: None,
            scope: None,
            expanded: BTreeSet::new(),
            rows: Vec::new(),
            selected: None,
            selected_ix: None,
            visible: false,
            focus: cx.focus_handle().tab_stop(true),
            choose_folder_focus: cx.focus_handle().tab_stop(true),
            scan: Job::default(),
            probe: Job::default(),
            picker: Job::default(),
            scan_error: None,
            source: None,
            start_when_checked: None,
            preview_error: None,
            looping: true,
            at: Time::ZERO,
            gain_db: 0.,
            scrubbing: false,
            cursor,
            level,
            _subscriptions: subscriptions,
        }
    }

    fn row(&self, ix: usize) -> Option<&FileRow> {
        if let Some(active) = self.active_location
            && let Some(child) = ix.checked_sub(active + 1)
        {
            self.rows
                .get(child)
                .or_else(|| self.locations.get(ix.saturating_sub(self.rows.len())))
        } else {
            self.locations.get(ix)
        }
    }

    fn len(&self) -> usize {
        self.locations.len() + self.rows.len()
    }

    fn selected(&self) -> Option<&FileRow> {
        self.selected_ix.and_then(|ix| self.row(ix))
    }

    pub(super) fn folder_search_focus(&self) -> Option<&FocusHandle> {
        self.root.is_none().then_some(&self.choose_folder_focus)
    }

    fn clear_source(&mut self) {
        self.probe.cancel();
        self.source = None;
        self.start_when_checked = None;
        self.preview_error = None;
        self.at = Time::ZERO;
        self.scrubbing = false;
    }
}

#[derive(Clone, Copy)]
enum FileMove {
    Previous,
    Next,
    First,
    Last,
}

impl FoilApp {
    fn files_shown(&self, window: &Window) -> bool {
        self.browser.active == BrowserTab::Files
            && self.panels.side == Some(Side::Browser)
            && self.layout(window).show_side
    }

    fn browser_project(&self) -> (u64, u64) {
        (self.session.origin(), self.session.revision())
    }

    pub(crate) fn browser_picker_open(&self) -> bool {
        self.browser.files.picker.task.is_some()
    }

    pub(crate) fn browser_root(&self) -> Option<&Path> {
        self.browser.files.root.as_deref()
    }

    pub(crate) fn browser_wav_duration(&self, path: &Path) -> Option<Time> {
        let source = self.browser.files.source.as_ref()?.as_ref().ok()?;
        (source.path() == path)
            .then(|| Time::from_frames(source.total_frames(), source.rate_hz()).ok())
            .flatten()
    }

    pub(crate) fn hide_browser_files(&mut self, cx: &mut Context<Self>) {
        self.browser.files.visible = false;
        self.browser.files.scan.cancel();
        self.browser.files.probe.cancel();
        self.browser.files.picker.cancel();
        self.browser.files.start_when_checked = None;
        self.stop_browser_preview(cx);
    }

    pub(crate) fn refresh_browser_scope(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_effects(window, cx);
        self.refresh_instruments(window, cx);
        let visible = self.files_shown(window);
        if visible != self.browser.files.visible {
            if visible {
                self.browser.files.visible = true;
                self.scan_browser_files(window, cx);
            } else {
                self.hide_browser_files(cx);
            }
        }
    }

    pub(crate) fn replace_browser_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_browser_files(cx);
        self.reset_effects_project();
        self.reset_instruments_project();
        let files = &mut self.browser.files;
        files.selected = None;
        files.selected_ix = None;
        files.clear_source();
        for tab in &mut self.browser.tabs {
            tab.selected = None;
        }
        self.refresh_browser_scope(window, cx);
    }

    pub(crate) fn revise_browser_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_instruments(window, cx);
        let files = &self.browser.files;
        if files.scan.task.is_some() || files.probe.task.is_some() || files.picker.task.is_some() {
            self.browser.files.picker.cancel();
            self.browser.files.probe.cancel();
            self.browser.files.start_when_checked = None;
            self.scan_browser_files(window, cx);
        }
    }

    fn choose_browser_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser_picker_open() || self.import.busy() || self.audio_modal() {
            return;
        }
        let stamp = self.browser_project();
        let (generation, _) = self.browser.files.picker.start();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(copy::PICKER.text(cx).into()),
        });
        self.browser.files.picker.task = Some(cx.spawn_in(window, async move |view, cx| {
            let picked = receiver.await;
            cx.update(|window, cx| {
                view.update(cx, |app, cx| {
                    if !app.files_shown(window)
                        || app.browser_project() != stamp
                        || !app.browser.files.picker.current(generation)
                    {
                        return;
                    }
                    app.browser.files.picker.cancel();
                    match picked {
                        Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                            if let Some(path) = paths.pop() {
                                let files = &mut app.browser.files;
                                let ix = files
                                    .locations
                                    .iter()
                                    .position(|row| *row.path == path)
                                    .or_else(|| {
                                        files.locations.iter().position(|row| {
                                            matches!(row.location, Some(Location::Chosen))
                                        })
                                    });
                                let ix = if let Some(ix) = ix {
                                    if *files.locations[ix].path != path {
                                        files.locations[ix] =
                                            FileRow::directory(path, Location::Chosen);
                                    }
                                    ix
                                } else {
                                    let ix = files.locations.len();
                                    files
                                        .locations
                                        .push(FileRow::directory(path, Location::Chosen));
                                    ix
                                };
                                app.activate_browser_location(ix, false, window, cx);
                            }
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => {
                            app.browser.files.scan_error =
                                Some(Notice::detail(copy::PICKER_FAILED, error))
                        }
                        Err(_) => app.browser.files.scan_error = Some(copy::PICKER_FAILED.into()),
                    }
                    cx.notify();
                })
                .ok();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn scan_browser_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.files_shown(window) {
            return;
        }
        let stamp = self.browser_project();
        let files = &mut self.browser.files;
        let Some(root) = files.root.clone() else {
            return;
        };
        let scope = files.scope.clone();
        let expanded = files.expanded.clone();
        let (generation, cancel) = files.scan.start();
        files.scan_error = None;
        let query = self.browser.tabs[BrowserTab::Files as usize].query.clone();
        let work =
            cx.background_spawn(async move { scan_files(root, scope, &expanded, &query, &cancel) });
        files.scan.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            cx.update(|window, cx| {
                view.update(cx, |app, cx| {
                    if !app.files_shown(window) || app.browser_project() != stamp || !app.browser.files.scan.current(generation) {
                        return;
                    }
                    let files = &mut app.browser.files;
                    files.scan.cancel();
                    match result {
                        Ok(scan) => {
                            files.root = Some(scan.root);
                            files.rows = scan.rows;
                            files.selected_ix = files.selected.as_ref().and_then(|path| {
                                (0..files.len()).position(|ix| files.row(ix).is_some_and(|row| row.path == *path))
                            });
                            if files.selected_ix.is_none() {
                                files.clear_source();
                                app.stop_browser_preview(cx);
                            } else if files.source.is_none() && files.probe.task.is_none() {
                                app.probe_browser_wav(window, cx);
                            }
                        }
                        Err((path, error)) => {
                            files.scan_error = Some(notice!(copy::folder_error, captured_path = path => ref, error = error => detail));
                        }
                    }
                    cx.notify();
                }).ok();
            }).ok();
        }));
        cx.notify();
    }

    fn activate_browser_location(
        &mut self,
        ix: usize,
        toggle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_browser_preview(cx);
        let files = &mut self.browser.files;
        let resume_search =
            files.root.is_none() && self.browser.tabs[BrowserTab::Files as usize].search_open;
        let path = Arc::clone(&files.locations[ix].path);
        let open = !(toggle && files.active_location == Some(ix));
        files.scan.cancel();
        files.scan_error = None;
        files.active_location = open.then_some(ix);
        files.root = open.then(|| path.to_path_buf());
        files.scope = None;
        files.rows.clear();
        files.expanded.clear();
        files.selected = Some(path);
        files.selected_ix = Some(ix);
        files.clear_source();
        self.browser.tabs[BrowserTab::Files as usize]
            .scroll
            .scroll_to_item(ix, ScrollStrategy::Nearest);
        if open {
            self.scan_browser_files(window, cx);
            if resume_search {
                self.browser.focus(window, cx);
            }
        } else {
            cx.notify();
        }
    }

    fn refresh_browser_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_browser_preview(cx);
        self.browser.files.clear_source();
        self.scan_browser_files(window, cx);
    }

    fn open_browser_parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(parent) = self.browser.files.scope.as_deref().and_then(Path::parent) {
            self.open_browser_ancestor(parent.to_path_buf(), window, cx);
        }
    }

    fn open_browser_ancestor(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files = &mut self.browser.files;
        files.expanded.retain(|expanded| path.starts_with(expanded));
        files.scope = (Some(path.as_path()) != files.root.as_deref()).then_some(path);
        self.scan_browser_files(window, cx);
    }

    fn fold_browser_folder(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let files = &mut self.browser.files;
        if files.expanded.contains(path) {
            files
                .expanded
                .retain(|expanded| !expanded.starts_with(path));
            files.scope = path
                .parent()
                .filter(|parent| Some(*parent) != files.root.as_deref())
                .map(Path::to_path_buf);
        } else {
            files.expanded.insert(path.to_path_buf());
            files.scope = Some(path.to_path_buf());
        }
        self.scan_browser_files(window, cx);
    }

    fn select_browser_row(
        &mut self,
        path: Arc<Path>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browser.files.selected.as_ref() != Some(&path) {
            self.stop_browser_preview(cx);
            let files = &mut self.browser.files;
            files.clear_source();
            files.selected = Some(path);
            files.selected_ix = Some(index);
            self.probe_browser_wav(window, cx);
        }
        self.browser.files.focus.focus(window, cx);
        cx.notify();
    }

    fn navigate_browser_files(
        &mut self,
        direction: FileMove,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files = &self.browser.files;
        let last = files.len().saturating_sub(1);
        let index = match direction {
            FileMove::First => 0,
            FileMove::Last => last,
            FileMove::Next => files.selected_ix.map_or(0, |ix| (ix + 1).min(last)),
            FileMove::Previous => files.selected_ix.map_or(last, |ix| ix.saturating_sub(1)),
        };
        if let Some(row) = files.row(index) {
            let path = Arc::clone(&row.path);
            self.browser.tabs[BrowserTab::Files as usize]
                .scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
            self.select_browser_row(path, index, window, cx);
        }
    }

    fn activate_browser_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.browser.files.selected() else {
            return;
        };
        if row.location.is_some() {
            let index = self
                .browser
                .files
                .locations
                .iter()
                .position(|location| location.path == row.path);
            if let Some(ix) = index {
                self.activate_browser_location(ix, true, window, cx);
            }
            return;
        }
        match row.kind {
            Kind::Directory => self.fold_browser_folder(&Arc::clone(&row.path), window, cx),
            Kind::Wav => self.play_browser_preview(window, cx),
            Kind::Midi => self.place_browser_file(window, cx),
        }
    }

    fn probe_browser_wav(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stamp = self.browser_project();
        let files = &mut self.browser.files;
        let Some(row) = files.selected().filter(|row| row.kind == Kind::Wav) else {
            return;
        };
        let path = Arc::clone(&row.path);
        let (generation, cancel) = files.probe.start();
        let probe_path = Arc::clone(&path);
        let work = cx.background_spawn(async move {
            if cancel.load(Relaxed) {
                return None;
            }
            let result = check_local_file(&probe_path)
                .map_err(anyhow::Error::from)
                .and_then(|()| crate::import::check_file(&probe_path));
            (!cancel.load(Relaxed)).then_some(result)
        });
        files.probe.task = Some(cx.spawn_in(window, async move |view, cx| {
            let Some(result) = work.await else { return };
            cx.update(|window, cx| {
                view.update(cx, |app, cx| {
                    if !app.files_shown(window) || app.browser_project() != stamp || !app.browser.files.probe.current(generation)
                        || app.browser.files.selected.as_ref() != Some(&path) {
                        return;
                    }
                    let files = &mut app.browser.files;
                    files.probe.cancel();
                    let result = result.map_err(|error| notice!(copy::file_error, path = path => ref, error = error => detail));
                    if let Ok(source) = &result
                        && let Ok(length) = Time::from_frames(source.total_frames(), source.rate_hz()) {
                        files.cursor.update(cx, |state, cx| {
                            state.set_max((length.seconds() as f32).max(0.01), window, cx);
                            state.set_value(files.at.seconds() as f32, window, cx);
                        });
                    }
                    let start = files.start_when_checked.take().filter(|_| result.is_ok());
                    files.source = Some(result);
                    if let Some(generation) = start
                        && app.audio.as_mut().and_then(|audio| audio.engine.as_mut())
                            .is_some_and(|engine| engine.poll().preview_generation == generation) {
                        app.play_browser_preview(window, cx);
                    }
                    cx.notify();
                }).ok();
            }).ok();
        }));
    }

    fn browser_preview_blocked(&self) -> Option<m::Message> {
        let Some(audio) = &self.audio else {
            return Some(copy::OUTPUT_REQUIRED);
        };
        if audio.status.panic_latched {
            Some(copy::PANIC)
        } else if self.recording_busy() {
            Some(copy::RECORDING)
        } else if audio.status.audition.is_some() {
            Some(copy::COMPARING)
        } else if audio.engine.is_none() || audio.status.selected.is_none() {
            Some(copy::OUTPUT_REQUIRED)
        } else if audio.status.state == PlaybackState::Fault && audio.status.actual.is_none() {
            Some(copy::OUTPUT_FAILED)
        } else {
            None
        }
    }

    fn play_browser_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.browser_preview_blocked() {
            self.browser.files.preview_error = Some(reason.into());
            cx.notify();
            return;
        }
        self.stop_piano_preview(cx);
        let files = &mut self.browser.files;
        let Some(Ok(source)) = files.source.as_ref() else {
            if files.probe.task.is_some() {
                files.start_when_checked = self
                    .audio
                    .as_mut()
                    .and_then(|audio| audio.engine.as_mut())
                    .map(|engine| engine.poll().preview_generation);
            }
            return;
        };
        if let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) {
            let length = Time::from_frames(source.total_frames(), source.rate_hz()).ok();
            let at = if length.is_some_and(|length| files.at < length) {
                files.at
            } else {
                Time::ZERO
            };
            let result = engine
                .start_preview(source.clone(), files.looping, files.gain_db)
                .and_then(|()| {
                    if at == Time::ZERO {
                        Ok(())
                    } else {
                        engine.seek_preview(at)
                    }
                });
            files.preview_error = result
                .err()
                .map(|error| Notice::detail(copy::PREVIEW_FAILED, error));
        }
        self.sync_audio_status(cx);
        self.ensure_audio_clock(cx);
        self.update_browser_preview_position(window, cx);
        cx.notify();
    }

    pub(crate) fn dismiss_browser_preview(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.files_shown(window)
            && (self.browser.files.start_when_checked.is_some()
                || self
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.status.preview.as_ref())
                    .is_some_and(|status| status.note_track.is_none() && status.is_active()))
        {
            self.stop_browser_preview(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    fn stop_browser_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(audio) = &mut self.audio
            && let Some(engine) = &mut audio.engine
        {
            engine.stop_file_preview();
            if let Some(status) = audio
                .status
                .preview
                .take_if(|status| status.note_track.is_none())
            {
                self.browser.files.at = status.position();
                cx.notify();
            }
        }
        self.browser.files.start_when_checked = None;
    }

    fn seek_browser_file(&mut self, at: Time, window: &mut Window, cx: &mut Context<Self>) {
        let files = &mut self.browser.files;
        if let Some(Ok(source)) = &files.source
            && let Ok(length) = Time::from_frames(source.total_frames(), source.rate_hz())
        {
            files.at = at.min(length);
            if let Some(audio) = &mut self.audio
                && let Some(status) = audio
                    .status
                    .preview
                    .as_ref()
                    .filter(|s| s.note_track.is_none())
                && let Some(engine) = &mut audio.engine
            {
                if status.is_active() {
                    files.preview_error = engine
                        .seek_preview(files.at)
                        .err()
                        .map(|error| Notice::detail(copy::PREVIEW_FAILED, error));
                } else {
                    engine.stop_file_preview();
                    audio.status.preview = None;
                }
            }
        }
        self.sync_audio_status(cx);
        self.update_browser_preview_position(window, cx);
        cx.notify();
    }

    fn apply_browser_preview_settings(&mut self, cx: &mut Context<Self>) {
        let files = &mut self.browser.files;
        if let Some(audio) = &mut self.audio
            && audio
                .status
                .preview
                .as_ref()
                .is_some_and(|status| status.note_track.is_none() && status.is_active())
            && let Some(engine) = &mut audio.engine
        {
            files.preview_error = engine
                .set_preview(files.looping, files.gain_db)
                .err()
                .map(|error| Notice::detail(copy::PREVIEW_FAILED, error));
        }
        self.sync_audio_status(cx);
        cx.notify();
    }

    pub(crate) fn update_browser_preview_position(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.files_shown(window) {
            let files = &mut self.browser.files;
            if let Some(status) = self
                .audio
                .as_ref()
                .and_then(|audio| audio.status.preview.as_ref())
                .filter(|status| status.note_track.is_none())
            {
                files.at = status.position();
            }
            let at = files.at.seconds() as f32;
            if !files.scrubbing && files.cursor.read(cx).value().start() != at {
                files
                    .cursor
                    .update(cx, |state, cx| state.set_value(at, window, cx));
            }
        }
    }

    fn place_browser_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composing(cx)
            && let Some(row) = self
                .browser
                .files
                .selected()
                .filter(|row| row.kind != Kind::Directory)
        {
            self.submit_browser_file(row.path.to_path_buf(), window, cx);
        }
    }

    pub(super) fn browser_files(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let files = &self.browser.files;
        let scope = files.scope.as_deref().or(files.root.as_deref());
        let p = palette(cx);
        let tab = &self.browser.tabs[BrowserTab::Files as usize];
        let searching = !tab.query.is_empty();
        let view = cx.weak_entity();
        let list = uniform_list("browser-file-results", files.len(), move |range, _, cx| {
            let Some(entity) = view.upgrade() else {
                return Vec::new();
            };
            let app = entity.read(cx);
            range
                .filter_map(|ix| {
                    app.browser
                        .files
                        .row(ix)
                        .map(|row| app.browser_file_row(ix, row, &view, cx))
                })
                .collect()
        })
        .size_full()
        .track_scroll(&tab.scroll);
        let scroll = tab.scroll.0.borrow().base_handle.clone();
        let status = if let Some(error) = &files.scan_error {
            Some(("browser-folder-error", error.render(cx)))
        } else if files.scan.task.is_some() {
            Some(("browser-folder-loading", copy::LOADING.text(cx).into()))
        } else if files.rows.is_empty() {
            scope
                .map(|path| {
                    (
                        "browser-folder-empty",
                        copy::empty(Locale::get(cx), path, searching).into(),
                    )
                })
                .or_else(|| {
                    files
                        .locations
                        .is_empty()
                        .then(|| ("browser-folder-empty", copy::CHOOSE_HINT.text(cx).into()))
                })
        } else {
            None
        };
        column()
            .id("browser-files")
            .key_context("FoilBrowserFiles")
            .on_action(
                cx.listener(|app, _: &PlaceFile, window, cx| app.place_browser_file(window, cx)),
            )
            .flex_1()
            .min_h_0()
            .child(self.browser_file_breadcrumb(cx))
            .when(self.browser.search_visible(BrowserTab::Files), |panel| {
                panel.child(self.browser_search(BrowserTab::Files, cx))
            })
            .child(
                column()
                    .id("browser-file-list")
                    .key_context("FoilFileList")
                    .track_focus(&files.focus)
                    .focus_visible(move |d| d.border_color(p.accent))
                    .border_1()
                    .border_color(p.browser_tree)
                    .bg(p.browser_tree)
                    .on_action(cx.listener(|app, _: &PreviousFile, window, cx| {
                        app.navigate_browser_files(FileMove::Previous, window, cx)
                    }))
                    .on_action(cx.listener(|app, _: &NextFile, window, cx| {
                        app.navigate_browser_files(FileMove::Next, window, cx)
                    }))
                    .on_action(cx.listener(|app, _: &FirstFile, window, cx| {
                        app.navigate_browser_files(FileMove::First, window, cx)
                    }))
                    .on_action(cx.listener(|app, _: &LastFile, window, cx| {
                        app.navigate_browser_files(FileMove::Last, window, cx)
                    }))
                    .on_action(cx.listener(|app, _: &OpenFile, window, cx| {
                        app.activate_browser_row(window, cx)
                    }))
                    .relative()
                    .min_h_0()
                    .flex_1()
                    .when_some(status, |tree, (id, message)| {
                        tree.child(status_label(id, message, p.secondary).mx(unit(BROWSER_INSET)))
                    })
                    .child(list)
                    .vertical_scrollbar(&scroll),
            )
            .child(self.browser_file_detail(cx))
    }

    fn browser_file_breadcrumb(&self, cx: &Context<Self>) -> Div {
        let files = &self.browser.files;
        let p = palette(cx);
        let mut crumb = row().min_w_0().flex_1().gap_1().child(copy::FILES.text(cx));
        if let (Some(ix), Some(root)) = (files.active_location, &files.root) {
            let location = &files.locations[ix];
            let mut parts = files
                .scope
                .as_deref()
                .and_then(|scope| scope.strip_prefix(root).ok())
                .into_iter()
                .flat_map(Path::components)
                .peekable();
            let mut path = root.clone();
            let mut name = location.label(cx);
            loop {
                crumb = crumb.child(
                    StudioIcon::ScrollRight
                        .icon()
                        .size(unit(10.))
                        .text_color(p.ink),
                );
                let Some(part) = parts.next() else {
                    crumb = crumb.child(div().min_w_0().truncate().child(name));
                    break;
                };
                let target = path.clone();
                let tooltip = display_path(&target).to_string();
                crumb = crumb.child(
                    button(
                        SharedString::from(format!("browser-crumb-{}", path.display())),
                        "",
                    )
                    .h_5()
                    .min_w_0()
                    .flex_shrink_1()
                    .accessibility_label(name.clone())
                    .tooltip(tooltip)
                    .child(div().min_w_0().truncate().child(name))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.open_browser_ancestor(target.clone(), window, cx)
                    })),
                );
                path.push(part);
                name = part.as_os_str().to_string_lossy().into_owned().into();
            }
        }
        browser_bar(cx)
            .child(crumb.overflow_hidden())
            .child(
                browser_icon_button("browser-choose-folder", copy::CHOOSE.text(cx), cx)
                    .track_focus(&files.choose_folder_focus)
                    .child(StudioIcon::Folder.icon().size(unit(16.)))
                    .disabled(self.browser_picker_open() || self.import.busy())
                    .on_click(
                        cx.listener(|app, _, window, cx| app.choose_browser_root(window, cx)),
                    ),
            )
            .when(files.root.is_some(), |bar| {
                bar.child(
                    browser_icon_button("browser-refresh-folder", copy::REFRESH.text(cx), cx)
                        .icon(IconName::RefreshCw)
                        .disabled(self.browser_picker_open())
                        .on_click(
                            cx.listener(|app, _, window, cx| app.refresh_browser_files(window, cx)),
                        ),
                )
            })
            .when(files.scope.is_some(), |bar| {
                bar.child(
                    browser_icon_button("browser-parent-folder", copy::UP.text(cx), cx)
                        .icon(IconName::ArrowUp)
                        .on_click(
                            cx.listener(|app, _, window, cx| app.open_browser_parent(window, cx)),
                        ),
                )
            })
            .child(self.browser_search_button(BrowserTab::Files, cx))
    }

    fn browser_file_detail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let files = &self.browser.files;
        let p = palette(cx);
        let selected = files.selected();
        let (icon, title, path) = selected.map_or_else(
            || {
                (
                    StudioIcon::Folder,
                    copy::FILES.text(cx).into(),
                    format!("/{}", copy::FILES.text(cx)).into(),
                )
            },
            |file| (file.icon(), file.label(cx), file.title.clone()),
        );
        let mut details = vec![path];
        if let Some(file) = selected {
            details.extend(
                match file.kind {
                    Kind::Directory => Some(copy::FOLDER),
                    Kind::Wav => None,
                    Kind::Midi => Some(copy::MIDI),
                }
                .map(|format| format.text(cx).into()),
            );
        }
        let wav = selected.is_some_and(|row| row.kind == Kind::Wav);
        browser_detail(
            "browser-file-detail",
            if wav {
                BROWSER_WAV_INFO_HEIGHT
            } else {
                BROWSER_INFO_HEIGHT
            },
            cx,
        )
        .when(wav, |d| d.max_h(relative(0.62)))
        .child(browser_info(icon, title, details, cx))
        .when(wav, |d| d.child(self.browser_preview_controls(cx)))
        .when_some(
            selected.filter(|file| file.kind != Kind::Directory),
            |d, file| {
                let target = self.browser_file_target(&file.path);
                let caption = self.file_drop_conflict(target, &[&file.path]).map_or_else(
                    || target.caption(&self.session, cx),
                    |reason| reason.text(cx),
                );
                d.child(
                    row()
                        .flex_none()
                        .gap_2()
                        .child(
                            button("browser-place-file", copy::ADD.text(cx))
                                .disabled(!self.allows_import())
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.place_browser_file(window, cx)
                                })),
                        )
                        .child(
                            div()
                                .text_size(BAR_CAPTION_SIZE)
                                .min_w_0()
                                .truncate()
                                .text_color(p.caption)
                                .child(m::import::drop_preview(
                                    Locale::get(cx),
                                    *self.session.tempo(),
                                    target.beat(),
                                    1,
                                    caption,
                                )),
                        ),
                )
            },
        )
    }

    fn browser_file_row(
        &self,
        index: usize,
        file: &FileRow,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let files = &self.browser.files;
        let directory = file.kind == Kind::Directory;
        let expanded = directory.then(|| {
            if file.location.is_some() {
                files
                    .active_location
                    .is_some_and(|ix| files.locations[ix].path == file.path)
            } else {
                files.expanded.contains(file.path.as_ref())
            }
        });
        let selected = files.selected.as_ref() == Some(&file.path);
        let label = file.label(cx);
        let accessible = if matches!(
            file.location,
            Some(Location::Desktop | Location::Documents | Location::Music)
        ) {
            label.clone()
        } else {
            file.title.clone()
        };
        let path = Arc::clone(&file.path);
        let view = view.clone();
        let mut item = div().id(Arc::clone(&file.path)).w_full();
        if !directory && self.allows_import() {
            item = item.on_drag(
                ExternalPaths([file.path.to_path_buf()].into_iter().collect()),
                |paths, _, _, cx| cx.new(|_| paths.clone()),
            );
        }
        item.child(
            browser_row("browser-file-row", selected, cx)
                .when_some(expanded, |row, expanded| row.aria_expanded(expanded))
                .accessibility_label(accessible)
                .tooltip(file.title.clone())
                .child(browser_tree_item(
                    file.depth.min(8),
                    expanded,
                    file.icon(),
                    label,
                    cx,
                ))
                .on_click(move |event, window, cx| {
                    view.update(cx, |app, cx| {
                        app.select_browser_row(Arc::clone(&path), index, window, cx);
                        if directory || event.click_count() == 2 {
                            app.activate_browser_row(window, cx);
                        }
                    })
                    .ok();
                }),
        )
    }

    fn browser_preview_controls(&self, cx: &mut Context<Self>) -> Div {
        let files = &self.browser.files;
        let p = palette(cx);
        let status = self
            .audio
            .as_ref()
            .and_then(|audio| audio.status.preview.as_ref())
            .filter(|status| status.note_track.is_none());
        let source = match files.source.as_ref() {
            Some(Ok(source)) => source,
            Some(Err(error)) => {
                return div().px(unit(BROWSER_INSET)).child(status_label(
                    "browser-file-error",
                    error.render(cx),
                    p.text,
                ));
            }
            None => {
                return div().px(unit(BROWSER_INSET)).child(status_label(
                    "browser-file-probing",
                    copy::PROBING.text(cx),
                    p.caption,
                ));
            }
        };
        let locale = Locale::get(cx);
        let elapsed = |seconds: f64| m::transport::elapsed_time(Duration::from_secs_f64(seconds));
        let total = elapsed(source.total_frames() as f64 / f64::from(source.rate_hz()));
        let position = status.map_or(files.at, foil_audio::PreviewStatus::position);
        let playing = status.is_some_and(foil_audio::PreviewStatus::is_active);
        let blocked = self.browser_preview_blocked();
        let error = files
            .preview_error
            .as_ref()
            .map(|error| error.render(cx))
            .or_else(|| {
                status
                    .and_then(|status| status.error.as_ref())
                    .map(|error| SharedString::from(error.as_ref()))
            });
        column()
            .flex_none()
            .py_1()
            .gap_1()
            .border_t_1()
            .border_color(p.hairline)
            .child(
                row()
                    .justify_between()
                    .gap_1()
                    .text_size(BAR_CAPTION_SIZE)
                    .font_family(MONO)
                    .text_color(p.caption)
                    .child(copy::format(
                        locale,
                        source.channels(),
                        source.rate_hz(),
                        &total,
                    ))
                    .child(elapsed(position.seconds())),
            )
            .child(
                Slider::new(&files.cursor)
                    .accessibility_label(copy::POSITION.text(cx))
                    .h_6(),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        button(
                            "browser-play-preview",
                            if playing { copy::STOP } else { copy::PREVIEW }.text(cx),
                        )
                        .xsmall()
                        .disabled(!playing && blocked.is_some())
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                if playing {
                                    app.stop_browser_preview(cx);
                                } else {
                                    app.play_browser_preview(window, cx);
                                }
                            },
                        )),
                    )
                    .child(
                        button("browser-loop-preview", copy::LOOP.text(cx))
                            .xsmall()
                            .selected(files.looping)
                            .toggled(files.looping)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.browser.files.looping = !app.browser.files.looping;
                                app.apply_browser_preview_settings(cx);
                            })),
                    )
                    .child(
                        Slider::new(&files.level)
                            .accessibility_label(copy::LEVEL.text(cx))
                            .h_6()
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(MONO)
                            .text_size(BAR_CAPTION_SIZE)
                            .text_color(p.caption)
                            .child(format!("{:+.1} dB", files.gain_db)),
                    ),
            )
            .when_some(error, |d, error| {
                d.child(status_label("browser-preview-error", error, p.text))
            })
            .when_some(blocked.filter(|_| !playing), |d, reason| {
                d.child(status_label(
                    "browser-preview-blocked",
                    reason.text(cx),
                    p.caption,
                ))
            })
            .when(
                status.is_some_and(|status| status.phase == PreviewPhase::Opening),
                |d| {
                    d.child(status_label(
                        "browser-preview-opening",
                        copy::OPENING.text(cx),
                        p.caption,
                    ))
                },
            )
    }
}
