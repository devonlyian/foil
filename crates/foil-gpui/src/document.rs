use std::{
    borrow::Cow,
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use foil_project::session::{
    Session,
    storage::{self, MediaRelocation, SaveTarget, StorageError},
};
use gpui_kit::{prelude::*, *};

use crate::{
    arrange::FoilApp,
    import::check_file,
    messages::{Message, Notice, notice, project as m},
    theme::palette,
};

mod collect;
mod export;
mod missing;
mod print;
mod recovery;
mod tempo;

pub(crate) use export::ExportRecords;
use export::ExportState;
use missing::MissingDialog;
pub(crate) use print::PrintRequest;
use print::PrintState;
pub(crate) use recovery::RecoveryDir;
use recovery::{RecordingRecovery, RecoveryFailure};

actions!(
    foil_project,
    [
        NewProject,
        OpenProject,
        SaveProject,
        SaveProjectAs,
        LocateMissingMedia,
        CollectMedia,
        ExportWav,
        ExportStems,
        ExportMidi,
        CancelExport,
        StartExport,
        StartPrint
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    tempo::bind_keys(cx);
    let (new, open, save, save_as, export) = if cfg!(target_os = "macos") {
        ("cmd-n", "cmd-o", "cmd-s", "cmd-shift-s", "cmd-e")
    } else {
        ("ctrl-n", "ctrl-o", "ctrl-s", "ctrl-shift-s", "ctrl-e")
    };
    cx.bind_keys([
        KeyBinding::new(new, NewProject, Some("Foil")),
        KeyBinding::new(open, OpenProject, Some("Foil")),
        KeyBinding::new(save, SaveProject, Some("Foil")),
        KeyBinding::new(save_as, SaveProjectAs, Some("Foil")),
        KeyBinding::new(export, ExportWav, Some("Foil")),
        KeyBinding::new("enter", StartExport, Some("FoilExport")),
        KeyBinding::new("enter", StartPrint, Some("FoilPrint")),
    ]);
}

pub(crate) struct DocumentState {
    pub(crate) path: Option<PathBuf>,
    next_request: u64,
    pub(crate) busy: Option<Busy>,
    // A native picker or prompt for the current request is waiting on the user. The request
    // still blocks other document commands, but no progress is shown until the user answers.
    awaiting_user: bool,
    task: Option<Task<()>>,
    pub(crate) prompt: Option<Task<()>>,
    pub(crate) status: Option<Notice>,
    missing: Option<MissingDialog>,
    export: ExportState,
    pub(crate) print: PrintState,
    pub(crate) tempo: tempo::TempoAnalysis,
    trap: FocusHandle,
    pub(crate) autosave: Option<Task<()>>,
    autosave_failed: bool,
    recovery_io: Option<async_channel::Receiver<()>>,
    recovery_generation: u64,
    protected_recovery: HashSet<PathBuf>,
    recording_recovery: RecordingRecovery,
    canceled: Arc<AtomicBool>,
}

impl DocumentState {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            path: None,
            next_request: 0,
            busy: None,
            awaiting_user: false,
            task: None,
            prompt: None,
            status: None,
            missing: None,
            export: ExportState::default(),
            print: PrintState::default(),
            tempo: tempo::TempoAnalysis::default(),
            trap: cx.focus_handle(),
            autosave: None,
            autosave_failed: false,
            recovery_io: None,
            recovery_generation: 0,
            protected_recovery: HashSet::new(),
            recording_recovery: RecordingRecovery::default(),
            canceled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn clear_request(&mut self) {
        self.busy = None;
        self.awaiting_user = false;
        self.task = None;
    }

    pub(crate) fn modal(&self) -> bool {
        self.missing.is_some() || self.export.modal() || self.print.modal() || self.tempo.modal()
    }

    pub(crate) fn cancel_collection(&mut self) {
        self.canceled.store(true, Ordering::Relaxed);
        self.canceled = Arc::new(AtomicBool::new(false));
    }

    pub(crate) fn reset_transients(&mut self) {
        self.clear_request();
        self.missing = None;
        self.export = ExportState::default();
        self.print = PrintState::default();
        self.tempo = tempo::TempoAnalysis::default();
        self.autosave = None;
        self.autosave_failed = false;
    }
}

impl Drop for DocumentState {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Relaxed);
    }
}

pub(crate) enum RecordingSnapshotFailure {
    Write(Notice),
    Release(Notice),
}

impl RecordingSnapshotFailure {
    pub(crate) fn notice(self) -> Notice {
        match self {
            Self::Write(message) | Self::Release(message) => message,
        }
    }
}

pub(crate) enum Busy {
    Saving,
    Opening,
    Version,
    RecoveringRecording,
    Locating,
    Collecting { done: usize, total: usize },
    ExportingMidi(MidiExportStage),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MidiExportStage {
    Checking,
    Writing,
    Publishing,
}

#[derive(Clone, Copy)]
pub(crate) enum Next {
    Close,
    New,
    Open,
    RecoverRecording,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RequestId {
    number: u64,
    origin: u64,
    revision: u64,
}

fn project_stem(path: Option<&Path>) -> Cow<'_, str> {
    path.and_then(Path::file_stem)
        .map_or(Cow::Borrowed("Untitled"), |name| name.to_string_lossy())
}

impl FoilApp {
    fn begin(&mut self, busy: Busy) -> RequestId {
        self.document.next_request += 1;
        self.document.busy = Some(busy);
        RequestId {
            number: self.document.next_request,
            origin: self.session.origin(),
            revision: self.session.revision(),
        }
    }

    fn current(&self, id: RequestId) -> bool {
        self.document.busy.is_some()
            && self.document.next_request == id.number
            && self.session.origin() == id.origin
    }

    pub(crate) fn version_pending(&self) -> bool {
        matches!(self.document.busy, Some(Busy::Version))
    }

    pub(crate) fn allows_document(&self) -> bool {
        self.allows_behind_print() && !self.document.print.modal() && !self.extension_modal()
    }

    /// `allows_document`, for the print dialog itself.
    fn allows_behind_print(&self) -> bool {
        !self.session.is_demo()
            && !self.live.visible
            && !self.document.tempo.modal()
            && !self.time.globals.busy()
            && !self.version_dialog_open()
            && !self.parameter_picker_open()
            && !self.recording_busy()
            && !self.recording_modal()
            && !self.replacing()
            && !self.import.busy()
            && !self.import.modal()
            && !self.adjustments.editing()
            && !self.mixer.overlay_open()
            && !self.audio_modal()
            && self.document.busy.is_none()
            && self.document.prompt.is_none()
            && self.document.missing.is_none()
            && !self.document.export.modal()
    }

    pub(crate) fn project_name(&self) -> Cow<'_, str> {
        project_stem(self.document.path.as_deref())
    }

    /// The project name as shown to the user, also before it is first saved.
    pub(crate) fn project_label(&self, cx: &App) -> String {
        self.document.path.as_deref().map_or_else(
            || m::UNTITLED.text(cx).to_owned(),
            |path| project_stem(Some(path)).into_owned(),
        )
    }

    pub(crate) fn project_title(&self, cx: &App) -> String {
        let name = self.project_label(cx);
        m::title(
            crate::messages::Locale::get(cx),
            &name,
            self.session.dirty(),
        )
    }

    pub(crate) fn sync_title(&self, window: &mut Window, cx: &App) {
        if self.live.visible {
            self.sync_live_title(window, cx);
        } else if !self.session.is_demo() {
            window.set_window_title(&self.project_title(cx));
            window.set_window_edited(self.session.dirty());
        }
    }

    pub(crate) fn project_feedback(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let busy = self
            .document
            .busy
            .as_ref()
            .filter(|_| !self.document.awaiting_user);
        let (id, role, label) = match busy {
            Some(busy) => {
                let label = match busy {
                    Busy::Saving => m::SAVING.text(cx).into(),
                    Busy::Opening => m::OPENING.text(cx).into(),
                    Busy::Version => crate::messages::history::WRITING_RECOVERY.text(cx).into(),
                    Busy::RecoveringRecording => {
                        crate::messages::recording::RECOVERING.text(cx).into()
                    }
                    Busy::Locating => m::LOCATING.text(cx).into(),
                    Busy::ExportingMidi(_) => return None, // Rendered beside the export cancel action.
                    Busy::Collecting { done, total } => {
                        m::collecting(crate::messages::Locale::get(cx), *done, *total).into()
                    }
                };
                ("project-progress", Role::Status, label)
            }
            None if self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.plugin_flush_pending()) =>
            {
                (
                    "project-progress",
                    Role::Status,
                    crate::messages::mixer::FLUSHING.text(cx).into(),
                )
            }
            None if self.recording_save_pending() => (
                "save-pending",
                Role::Status,
                crate::messages::recording::SAVE_PENDING.text(cx).into(),
            ),
            None => (
                "project-status",
                Role::Alert,
                self.document.status.as_ref()?.render(cx),
            ),
        };
        Some(
            div()
                .id(id)
                .role(role)
                .test_support()
                .aria_label(label.clone())
                .min_w_0()
                .truncate()
                .text_color(palette(cx).secondary)
                .child(label),
        )
    }

    pub(crate) fn save_project(
        &mut self,
        as_new: bool,
        next: Option<Next>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.recording_busy() && !as_new && next.is_none() {
            self.defer_recording_save(cx);
            return;
        }
        if self.refuse_during_recording(cx) {
            return;
        }
        if !self.allows_document() {
            self.document.status = Some(m::SAVE_BLOCKED.into());
            cx.notify();
            return;
        }
        self.start_save(as_new, next, window, cx);
    }

    fn start_save(
        &mut self,
        as_new: bool,
        next: Option<Next>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.after_plugin_flush(window, cx, move |app, result, window, cx| match result {
            Ok(())
                if !app.replacing()
                    && app.document.busy.is_none()
                    && !app.refuse_during_recording(cx) =>
            {
                app.write_after_plugin_flush(as_new, next, window, cx);
            }
            Ok(()) => {
                app.document.status = Some(m::SAVE_BLOCKED.into());
                cx.notify();
            }
            Err(error) => {
                app.document.status = Some(error);
                app.recording_recovery_save_aborted(next, window, cx);
                cx.notify();
            }
        });
    }

    fn write_after_plugin_flush(
        &mut self,
        as_new: bool,
        next: Option<Next>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.begin(Busy::Saving);
        if !as_new && let Some(path) = self.document.path.clone() {
            self.write_project(id, SaveTarget::Existing(path), next, window, cx);
            return;
        }

        let fallback;
        let dir = match self
            .document
            .path
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
        {
            Some(dir) => dir,
            None => {
                fallback = dirs::document_dir()
                    .or_else(dirs::home_dir)
                    .unwrap_or_else(|| PathBuf::from("."));
                &fallback
            }
        };
        let selection = cx.prompt_for_new_path(dir, Some(&self.project_name()));
        self.document.awaiting_user = true;
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let selected = selection.await;
            view.update_in(cx, |app, window, cx| {
                if !app.current(id) {
                    return;
                }
                app.document.awaiting_user = false;
                match selected {
                    Ok(Ok(Some(path))) => {
                        app.write_project(id, SaveTarget::New(path), next, window, cx);
                        return;
                    }
                    Ok(Ok(None)) => {
                        if matches!(next, Some(Next::RecoverRecording)) {
                            app.document.status = None;
                        }
                    }
                    Ok(Err(e)) => {
                        app.document.status = Some(notice!(m::picker_error, error = e => detail))
                    }
                    Err(_) => app.document.status = Some(m::PICKER_LOST.into()),
                }
                app.document.clear_request();
                app.recording_recovery_save_aborted(next, window, cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn write_project(
        &mut self,
        id: RequestId,
        target: SaveTarget,
        next: Option<Next>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let point = self.session.save_point();
        let file = match self.session.to_project_file() {
            Ok(file) => file.with_media_home(self.document.path.as_deref().and_then(Path::parent)),
            Err(e) => {
                self.document.clear_request();
                self.document.status = Some(
                    notice!(m::save_error, name = self.project_name().into_owned() => ref, error = e => ref),
                );
                self.recording_recovery_save_aborted(next, window, cx);
                cx.notify();
                return;
            }
        };
        let as_new = matches!(target, SaveTarget::New(_));
        let write = cx.background_spawn(async move {
            storage::save_with_recordings(file, target, |path| {
                check_file(path).map_err(|error| StorageError::Io(io::Error::other(error)))
            })
        });
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = write.await;
            let Ok(cleanup) = view.update_in(cx, |app, window, cx| {
                if !app.current(id) {
                    return None;
                }
                match result {
                    Ok((path, relocated)) => {
                        let cleanup = app.clean_saved_recovery(&path, as_new, cx);
                        if !relocated.is_empty() {
                            app.rebase_saved_recordings(&relocated, window, cx);
                        }
                        app.session.mark_saved(point);
                        app.document.path = Some(path);
                        app.document.status = None;
                        app.document.autosave_failed = false;
                        app.sync_title(window, cx);
                        if app.session.dirty() {
                            app.schedule_autosave(window, cx);
                        }
                        cx.notify();
                        Some(cleanup)
                    }
                    Err(e) => {
                        app.document.clear_request();
                        app.document.status = Some(notice!(m::save_error, name = app.project_name().into_owned() => ref, error = e => ref));
                        app.recording_recovery_save_aborted(next, window, cx);
                        cx.notify();
                        None
                    }
                }
            }) else {
                return;
            };
            let Some(cleanup) = cleanup else {
                return;
            };
            let error = cleanup.recv().await.ok().and_then(Result::err);
            view.update_in(cx, |app, window, cx| {
                if !app.current(id) {
                    return;
                }
                app.document.clear_request();
                if app.session.dirty() {
                    app.recording_recovery_save_aborted(next, window, cx);
                } else if let Some(next) = next {
                    app.proceed(next, window, cx);
                }
                if let Some(error) = error {
                    app.document.status = Some(notice!(m::discard_error, error = error => detail));
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn rebase_saved_recordings(
        &mut self,
        relocated: &[MediaRelocation],
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let structure = self.session.structure_revision();
        let revision = self.session.revision();
        self.session.rebase_recordings(relocated);
        if self.session.revision() != revision {
            self.stop_piano_preview(cx);
        }
        if self.session.structure_revision() != structure {
            let range = self.audio_loop();
            if let Some(audio) = &mut self.audio {
                audio.apply_clip_edit(&self.session, range);
            }
            self.sync_audio_status(cx);
            self.ensure_audio_clock(cx);
            if let Some(waveforms) = &mut self.waveforms {
                waveforms.reconcile(&self.session);
            }
            self.refresh_waveforms(window);
        }
    }

    pub(crate) fn request(&mut self, next: Next, window: &mut Window, cx: &mut Context<Self>) {
        if self.version_pending()
            || self.refuse_during_recording(cx)
            || self.refuse_during_export(cx)
            || self.refuse_during_print(cx)
        {
            return;
        }
        self.after_plugin_flush(window, cx, move |app, result, window, cx| match result {
            Ok(()) => app.request_after_plugin_flush(next, window, cx),
            Err(error) => {
                app.document.status = Some(error);
                cx.notify();
            }
        });
    }

    fn request_after_plugin_flush(
        &mut self,
        next: Next,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.session.dirty() {
            if self.document.autosave.is_some() {
                self.discard_then(next, window, cx);
            } else {
                self.proceed(next, window, cx);
            }
            return;
        }
        let origin = self.session.origin();
        let revision = self.session.revision();
        let detail = self.recording_archive(cx).map_or(
            Cow::Borrowed(m::SAVE_CHANGES_DETAIL.text(cx)),
            |path| {
                Cow::Owned(crate::messages::recording::archive_reminder(
                    crate::messages::Locale::get(cx),
                    m::SAVE_CHANGES_DETAIL.text(cx),
                    &path,
                ))
            },
        );
        let response = window.prompt(
            PromptLevel::Warning,
            &m::save_changes_title(crate::messages::Locale::get(cx), &self.project_name()),
            Some(&detail),
            &[
                PromptButton::new(m::SAVE.text(cx)),
                PromptButton::new(m::DONT_SAVE.text(cx)),
                PromptButton::cancel(m::CANCEL.text(cx)),
            ],
            cx,
        );
        self.document.prompt = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = response.await;
            view.update_in(cx, |app, window, cx| {
                app.document.prompt = None;
                if app.session.origin() == origin {
                    match answer {
                        Ok(0) => {
                            app.close_missing_media(window, cx);
                            app.close_export(window, cx);
                            app.close_print(window, cx);
                            app.save_project(false, Some(next), window, cx);
                        }
                        Ok(1) if app.session.revision() == revision => {
                            app.close_missing_media(window, cx);
                            app.close_export(window, cx);
                            app.close_print(window, cx);
                            app.discard_then(next, window, cx);
                        }
                        _ if matches!(next, Next::RecoverRecording) => {
                            app.recording_recovery_failed(
                                crate::messages::recording::CANCELED.into(),
                                window,
                                cx,
                            );
                        }
                        _ => {}
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn recording_recovery_save_aborted(
        &mut self,
        next: Option<Next>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(next, Some(Next::RecoverRecording)) {
            let error = self
                .document
                .status
                .clone()
                .unwrap_or_else(|| crate::messages::recording::CANCELED.into());
            self.recording_recovery_failed(error, window, cx);
        }
    }

    fn proceed(&mut self, next: Next, window: &mut Window, cx: &mut Context<Self>) {
        match next {
            Next::Close => {
                self.import.cancel();
                self.assistant.close(window, cx);
                window.remove_window();
            }
            Next::New => self.replace_session(Session::empty(), None, window, cx),
            Next::Open => self.open_picker(window, cx),
            Next::RecoverRecording => self.open_recording_recovery(window, cx),
        }
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.begin(Busy::Opening);
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(m::OPEN_PICKER.text(cx).into()),
        });
        self.document.awaiting_user = true;
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let selected = response.await;
            view.update_in(cx, |app, window, cx| {
                if !app.current(id) {
                    return;
                }
                app.document.awaiting_user = false;
                match selected {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            if path
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case(storage::EXTENSION))
                            {
                                app.check_project_recovery(id, path, window, cx);
                                return;
                            }
                            app.document.status = Some(m::NOT_PROJECT.into());
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        app.document.status = Some(notice!(m::picker_error, error = e => detail))
                    }
                    Err(_) => app.document.status = Some(m::PICKER_LOST.into()),
                }
                app.document.clear_request();
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn load_project(
        &mut self,
        id: RequestId,
        path: PathBuf,
        recovery: Option<PathBuf>,
        notice: Option<Notice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let load = cx.background_spawn(async move {
            let canonical = match path.canonicalize() {
                Ok(canonical) => canonical,
                Err(error) => return (path, None, Err(error.into())),
            };
            let result =
                storage::read_project(recovery.as_deref().unwrap_or(&canonical)).and_then(|file| {
                    let session = file.open(canonical.parent(), |p| check_file(p).ok())?;
                    Ok((canonical, session))
                });
            (path, recovery, result)
        });
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let (chosen, recovery, result) = load.await;
            view.update_in(cx, |app, window, cx| {
                if !app.open_request_current(id, cx) {
                    return;
                }
                match (result, recovery) {
                    (Ok((path, mut session)), recovery) => {
                        if recovery.is_some() {
                            session.mark_unsaved();
                        }
                        app.finish_project_open(session, path, notice, window, cx);
                    }
                    (Err(_), Some(recovery)) => {
                        app.quarantine_recovery(
                            id,
                            recovery,
                            RecoveryFailure::Project(chosen),
                            window,
                            cx,
                        );
                    }
                    (Err(e), None) => {
                        app.document.clear_request();
                        let name = crate::messages::import::file_name(&chosen);
                        let error = format!("{e:#}");
                        app.document.status = Some(Notice::formatted(move |locale| {
                            let notice = notice.as_ref().map(|notice| notice.in_locale(locale));
                            m::with_notice(m::open_error(locale, &name, &error), notice.as_deref())
                        }));
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
    }
}
