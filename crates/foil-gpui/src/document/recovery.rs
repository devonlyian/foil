use std::{fs, io, time::Duration};

use async_channel::Receiver;
use foil_audio::recording::RecordingRegistration;
use foil_project::session::{
    storage::ProjectFile,
    versions::{VersionOp, VersionTransition},
};

use super::*;
use crate::messages::{history as hm, recording as rm};

mod recording;
pub(super) use recording::RecordingRecovery;

const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);

pub(crate) struct RecoveryDir(pub(crate) Option<PathBuf>);
impl Global for RecoveryDir {}

pub(super) enum RecoveryFailure {
    Project(PathBuf),
    Untitled(StorageError),
}

pub(crate) type VersionCompletion =
    Box<dyn FnOnce(&mut FoilApp, Result<(), Notice>, &mut Window, &mut Context<FoilApp>)>;

struct VersionRecovery {
    generation: u64,
    target: PathBuf,
    project_dir: Option<PathBuf>,
    previous: Option<ProjectFile>,
    restart_autosave: bool,
}

pub(super) fn recovery_dir(cx: &App) -> Option<&Path> {
    cx.try_global::<RecoveryDir>()?.0.as_deref()
}

fn untitled_recovery(cx: &App) -> Option<PathBuf> {
    Some(recovery_dir(cx)?.join(format!("untitled.{}", storage::RECOVERY_EXTENSION)))
}

impl DocumentState {
    pub(super) fn recovery_path(&self, cx: &App) -> Option<PathBuf> {
        self.path
            .as_deref()
            .map(storage::recovery_path)
            .or_else(|| untitled_recovery(cx))
    }

    fn recovery_io<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
        cx: &App,
    ) -> Receiver<T> {
        // Once a write starts, dropping its foreground task cannot stop it. Let
        // disk operations finish in order so cleanup cannot race an older write.
        let (finished, completion) = async_channel::bounded::<()>(1);
        self.recovery_generation += 1;
        let previous = self.recovery_io.replace(completion);
        let (answer, result) = async_channel::bounded(1);
        cx.background_spawn(async move {
            if let Some(previous) = previous {
                // The predecessor closes this channel when its disk operation ends.
                previous.recv().await.ok();
            }
            // A superseded debounce or a closed window no longer needs the result.
            answer.try_send(work()).ok();
            drop(finished);
        })
        .detach();
        result
    }

    /// Publish a snapshot containing all applied passes before clearing the on-disk journal.
    /// A failed write leaves the journal available for the next recovery attempt.
    pub(crate) fn persist_recording_snapshot(
        &mut self,
        file: ProjectFile,
        project: Option<&Path>,
        registration: RecordingRegistration,
        cx: &App,
    ) -> Result<Receiver<Result<(), RecordingSnapshotFailure>>, RecordingSnapshotFailure> {
        let target = project
            .map(storage::recovery_path)
            .or_else(|| untitled_recovery(cx))
            .ok_or_else(|| RecordingSnapshotFailure::Write(rm::NO_RECOVERY_FOLDER.into()))?;
        if self.protected_recovery.contains(&target) {
            return Err(RecordingSnapshotFailure::Write(
                rm::SNAPSHOT_PROTECTED.into(),
            ));
        }
        let base = project.and_then(Path::parent).map(Path::to_owned);
        self.autosave = None;
        Ok(self.recovery_io(
            move || {
                storage::write_recovery(file, &target, base.as_deref()).map_err(|error| {
                    RecordingSnapshotFailure::Write(notice!(rm::snapshot_error, path = target.clone() => ref, error = error => detail))
                })?;
                registration.release().map_err(|error| {
                    RecordingSnapshotFailure::Release(notice!(rm::release_error, path = target => ref, error = error => detail))
                })
            },
            cx,
        ))
    }
}

impl FoilApp {
    fn needs_recovery(&self) -> bool {
        self.session.dirty()
            || self
                .session
                .versions()
                .checkpoints()
                .next_back()
                .is_some_and(|checkpoint| !self.session.checkpoint_is_saved(checkpoint.id()))
    }

    /// Returns false when the requested version already matches the working state.
    pub(crate) fn request_version(
        &mut self,
        op: VersionOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool, Notice> {
        if let Some(blocked) = self.version_blocked(cx) {
            return Err(blocked.into());
        }
        let transition = self
            .session
            .prepare_version(op)
            .map_err(hm::version_error)?;
        if !transition.has_changes() {
            return Ok(false);
        }
        self.publish_version_transition(transition, None, window, cx)?;
        Ok(true)
    }

    pub(crate) fn publish_version_transition(
        &mut self,
        transition: VersionTransition,
        completion: Option<VersionCompletion>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Notice> {
        if let Some(blocked) = self.version_blocked(cx) {
            return Err(blocked.into());
        }
        let target = self
            .document
            .recovery_path(cx)
            .ok_or_else(|| Notice::from(hm::NO_RECOVERY_FOLDER))?;
        if self.document.protected_recovery.contains(&target) {
            return Err(hm::RECOVERY_PROTECTED.into());
        }
        let previous = self
            .needs_recovery()
            .then(|| self.session.to_project_file())
            .transpose()
            .map_err(|error| notice!(hm::recovery_error, path = target.clone() => ref, error = error => detail))?;
        let file = transition
            .project_file()
            .map_err(|error| notice!(hm::recovery_error, path = target.clone() => ref, error = error => detail))?;
        let project_dir = self
            .document
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_owned);
        let restart_autosave = self.document.autosave.take().is_some();
        self.document.status = None;
        let request = self.begin(Busy::Version);
        let (write_path, write_dir) = (target.clone(), project_dir.clone());
        let written = self.document.recovery_io(
            move || storage::write_recovery(file, &write_path, write_dir.as_deref()),
            cx,
        );
        let recovery = VersionRecovery {
            generation: self.document.recovery_generation,
            target,
            project_dir,
            previous,
            restart_autosave,
        };
        // Do not drop this completion when resetting document transients: a
        // candidate already on disk may still need rollback after a stale result.
        cx.spawn_in(window, async move |view, cx| {
            let result = written
                .recv()
                .await
                .unwrap_or_else(|error| Err(StorageError::Io(io::Error::other(error))));
            view.update_in(cx, |app, window, cx| {
                let result = app.finish_version(request, transition, recovery, result, window, cx);
                if let Some(completion) = completion {
                    completion(app, result, window, cx);
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
        Ok(())
    }

    fn finish_version(
        &mut self,
        request: RequestId,
        transition: VersionTransition,
        recovery: VersionRecovery,
        result: Result<(), StorageError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Notice> {
        let owns_request = self.version_pending() && self.document.next_request == request.number;
        if owns_request {
            self.document.clear_request();
        }
        let current_document = self.session.versions().project_id() == transition.project_id();
        let current_target =
            current_document && self.document.recovery_path(cx).as_ref() == Some(&recovery.target);
        let current = owns_request
            && current_target
            && self.session.origin() == request.origin
            && self.session.revision() == request.revision
            && transition.is_current(&self.session);
        let published = result.is_ok() || matches!(&result, Err(StorageError::RecoverySync(_)));
        let failure = if !current {
            owns_request.then(|| hm::STALE.into())
        } else if let Err(error) = result {
            Some(
                notice!(hm::recovery_error, path = recovery.target.clone() => ref, error = error => detail),
            )
        } else {
            let previous = self.session.versions().active_branch();
            let changed_branch = previous != transition.active_branch();
            let location = changed_branch.then(|| self.branch_location());
            let changed_song = transition.changes_song();
            let structure = self.session.structure_revision();
            let selected_row = self.time.track_index(self.selected);
            match self.session.commit_version(transition) {
                Ok(()) => {
                    self.document.autosave_failed = false;
                    self.version_succeeded(window, cx);
                    if let Some(location) = location {
                        self.switched_branch(previous, location, window, cx);
                    } else if changed_song {
                        self.restored_song(structure, selected_row, window, cx);
                    } else {
                        self.sync_title(window, cx);
                    }
                    cx.notify();
                    return Ok(());
                }
                Err(error) => Some(hm::version_error(error)),
            }
        };
        if let Some(failure) = &failure {
            self.version_failed(failure.clone(), cx);
        }
        // A later queued recovery operation already supersedes this candidate.
        // Otherwise correct only the path and generation we published.
        if published
            && self.document.recovery_generation == recovery.generation
            && !self.document.protected_recovery.contains(&recovery.target)
        {
            self.repair_version_recovery(recovery, current_target, window, cx);
        } else if owns_request && recovery.restart_autosave {
            self.schedule_autosave(window, cx);
        }
        cx.notify();
        Err(failure.unwrap_or_else(|| hm::STALE.into()))
    }

    fn repair_version_recovery(
        &mut self,
        recovery: VersionRecovery,
        current_target: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let VersionRecovery {
            target,
            project_dir,
            previous,
            ..
        } = recovery;
        let replacement = if current_target {
            self.needs_recovery()
                .then(|| self.session.to_project_file())
                .transpose()
        } else {
            Ok(previous)
        };
        let file = match replacement {
            Ok(file) => file,
            Err(error) => {
                self.version_failed(
                    notice!(hm::repair_error, path = target => ref, error = error => detail),
                    cx,
                );
                return;
            }
        };
        let repair_path = target.clone();
        let result = self.document.recovery_io(
            move || match file {
                Some(file) => storage::write_recovery(file, &repair_path, project_dir.as_deref()),
                None => storage::remove_recovery(&repair_path).map_err(StorageError::from),
            },
            cx,
        );
        let generation = self.document.recovery_generation;
        cx.spawn_in(window, async move |view, cx| {
            if let Ok(Err(error)) = result.recv().await {
                view.update_in(cx, |app, _, cx| {
                    if app.document.recovery_generation == generation {
                        app.version_failed(notice!(hm::repair_error, path = target => ref, error = error => detail), cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn schedule_autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.version_pending()
            || self.session.is_demo()
            || (self.document.path.is_none() && recovery_dir(cx).is_none())
        {
            return;
        }
        let timer = cx.background_executor().timer(AUTOSAVE_DELAY);
        self.document.autosave = Some(cx.spawn_in(window, async move |view, cx| {
            timer.await;
            let Ok(Some(result)) = view.update_in(cx, |app, _, cx| app.write_recovery(cx)) else {
                return;
            };
            if let Ok(result) = result.recv().await {
                view.update_in(cx, |app, _, cx| app.finish_autosave(result, cx))
                    .ok();
            }
        }));
    }

    fn write_recovery(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Receiver<Result<(), StorageError>>> {
        let target = self.document.recovery_path(cx)?;
        if self.document.protected_recovery.contains(&target) {
            self.document.autosave = None;
            return None;
        }
        let file = if self.needs_recovery() {
            match self.session.to_project_file() {
                Ok(file) => Some(file),
                Err(error) => {
                    self.finish_autosave(Err(error), cx);
                    return None;
                }
            }
        } else {
            None
        };
        let project = self.document.path.clone();
        Some(self.document.recovery_io(
            move || {
                if let Some(file) = file {
                    storage::write_recovery(
                        file,
                        &target,
                        project.as_deref().and_then(Path::parent),
                    )
                } else {
                    storage::remove_recovery(&target).map_err(StorageError::from)
                }
            },
            cx,
        ))
    }

    fn finish_autosave(&mut self, result: Result<(), StorageError>, cx: &mut Context<Self>) {
        self.document.autosave = None;
        match result {
            Ok(()) => self.document.autosave_failed = false,
            Err(error) if !self.document.autosave_failed => {
                self.document.autosave_failed = true;
                self.document.status = Some(notice!(m::autosave_error, error = error => detail));
                cx.notify();
            }
            Err(_) => {}
        }
    }

    pub(super) fn clean_saved_recovery(
        &mut self,
        path: &Path,
        as_new: bool,
        cx: &App,
    ) -> Receiver<io::Result<()>> {
        self.document.autosave = None;
        let target = storage::recovery_path(path);
        let previous = as_new
            .then(|| self.document.recovery_path(cx))
            .flatten()
            .filter(|old| old != &target && !self.document.protected_recovery.contains(old));
        self.document.protected_recovery.remove(&target);
        self.document.recovery_io(
            move || {
                let result = storage::remove_recovery(&target);
                let previous = previous.as_deref().map_or(Ok(()), storage::remove_recovery);
                result.and(previous)
            },
            cx,
        )
    }

    fn discard_recovery(&mut self, cx: &App) -> Option<Receiver<io::Result<()>>> {
        self.document.autosave = None;
        let path = self.document.recovery_path(cx)?;
        if self.document.protected_recovery.contains(&path) {
            return None;
        }
        Some(
            self.document
                .recovery_io(move || storage::remove_recovery(&path), cx),
        )
    }

    pub(super) fn discard_then(&mut self, next: Next, window: &mut Window, cx: &mut Context<Self>) {
        // Opening can still be canceled or fail. Keep recovery until the swap.
        if matches!(next, Next::Open | Next::RecoverRecording) {
            self.proceed(next, window, cx);
            return;
        }
        let Some(cleanup) = self.discard_recovery(cx) else {
            self.proceed(next, window, cx);
            return;
        };
        let revision = self.session.revision();
        self.document.prompt = Some(cx.spawn_in(window, async move |view, cx| {
            let error = cleanup.recv().await.ok().and_then(Result::err);
            view.update_in(cx, |app, window, cx| {
                app.document.prompt = None;
                if app.session.revision() == revision {
                    app.proceed(next, window, cx);
                }
                if let Some(error) = error {
                    app.document.status = Some(notice!(m::discard_error, error = error => detail));
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn finish_project_open(
        &mut self,
        session: Session,
        path: PathBuf,
        notice: Option<Notice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reopened_recovery = session.dirty() && self.document.path.as_deref() == Some(&path);
        let cleanup =
            if !reopened_recovery && (self.session.dirty() || self.document.autosave.is_some()) {
                self.discard_recovery(cx)
            } else {
                None
            };
        self.replace_session(session, Some(path), window, cx);
        self.document.status = notice;
        self.open_missing_media(window, cx);
        if let Some(cleanup) = cleanup {
            let id = self.begin(Busy::Opening);
            self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
                let error = cleanup.recv().await.ok().and_then(Result::err);
                view.update_in(cx, |app, _, cx| {
                    if app.current(id) {
                        app.document.clear_request();
                        if let Some(error) = error {
                            let old = app.document.status.take();
                            let error = format!("{error:#}");
                            app.document.status = Some(Notice::formatted(move |locale| {
                                let old = old.as_ref().map(|status| status.in_locale(locale));
                                m::with_notice(m::discard_error(locale, &error), old.as_deref())
                            }));
                        }
                        cx.notify();
                    }
                })
                .ok();
            }));
        }
    }

    pub(super) fn check_project_recovery(
        &mut self,
        id: RequestId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let check = cx.background_spawn(async move {
            let recovery =
                storage::recovery_path(&path.canonicalize().unwrap_or_else(|_| path.clone()));
            (path, recovery.is_file().then_some(recovery))
        });
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let (path, recovery) = check.await;
            view.update_in(cx, |app, window, cx| {
                if app.open_request_current(id, cx) {
                    if let Some(recovery) = recovery.filter(|target| {
                        // “Don’t save” also applies when reopening this same project.
                        !app.session.dirty()
                            || app.document.recovery_path(cx).as_ref() != Some(target)
                    }) {
                        app.prompt_recovery(id, Some(path), recovery, window, cx);
                    } else {
                        app.load_project(id, path, None, None, window, cx);
                    }
                }
            })
            .ok();
        }));
    }

    pub(crate) fn offer_startup_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.allows_document() {
            return;
        }
        if self.document.path.is_some() || self.session.dirty() || !self.session.clips().is_empty()
        {
            self.scan_recording_recovery(window, cx);
        } else {
            self.offer_untitled_recovery(window, cx);
        }
    }

    fn offer_untitled_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = untitled_recovery(cx) else {
            return;
        };
        let id = self.begin(Busy::Opening);
        // Nothing opens until the user chooses Recover, so the check and prompt stay quiet.
        self.document.awaiting_user = true;
        let check = cx.background_spawn(async move { path.is_file().then_some(path) });
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let recovery = check.await;
            view.update_in(cx, |app, window, cx| {
                if !app.current(id) {
                    return;
                }
                match recovery {
                    Some(path) if app.session.revision() == id.revision => {
                        app.prompt_recovery(id, None, path, window, cx);
                    }
                    other => {
                        app.document.protected_recovery.extend(other);
                        app.document.clear_request();
                        app.scan_recording_recovery(window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn prompt_recovery(
        &mut self,
        id: RequestId,
        project: Option<PathBuf>,
        recovery: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.document.task = None;
        let title = project.as_deref().map(|path| {
            m::recover_title(crate::messages::Locale::get(cx), &project_stem(Some(path)))
        });
        let buttons = [
            PromptButton::ok(m::RECOVER.text(cx)),
            PromptButton::new(m::DISCARD.text(cx)),
            PromptButton::cancel(m::CANCEL.text(cx)),
        ];
        let response = window.prompt(
            PromptLevel::Info,
            title.as_deref().unwrap_or(m::RECOVER_UNTITLED.text(cx)),
            Some(m::RECOVER_DETAIL.text(cx)),
            &buttons[..if project.is_some() { 3 } else { 2 }],
            cx,
        );
        self.document.awaiting_user = true;
        self.document.prompt = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = response.await;
            view.update_in(cx, |app, window, cx| {
                app.document.prompt = None;
                if !app.open_request_current(id, cx) {
                    if project.is_none() && app.document.busy.is_none() {
                        app.document.protected_recovery.insert(recovery);
                        app.scan_recording_recovery(window, cx);
                    }
                    return;
                }
                // Discarding Untitled recovery only deletes the file; nothing is opening.
                app.document.awaiting_user = project.is_none() && matches!(answer, Ok(1));
                match answer {
                    Ok(0) => {
                        if let Some(project) = project {
                            app.load_project(id, project, Some(recovery), None, window, cx);
                        } else {
                            app.load_untitled_recovery(id, recovery, window, cx);
                        }
                    }
                    Ok(1) => app.discard_open_recovery(id, project, recovery, window, cx),
                    _ => {
                        app.document.clear_request();
                        if project.is_none() {
                            app.document.protected_recovery.insert(recovery);
                            app.scan_recording_recovery(window, cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn discard_open_recovery(
        &mut self,
        id: RequestId,
        project: Option<PathBuf>,
        recovery: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cleanup = self
            .document
            .recovery_io(move || (storage::remove_recovery(&recovery), recovery), cx);
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let Ok((result, recovery)) = cleanup.recv().await else {
                return;
            };
            view.update_in(cx, |app, window, cx| {
                if result.is_ok() {
                    app.document.protected_recovery.remove(&recovery);
                } else if project.is_none() {
                    app.document.protected_recovery.insert(recovery.clone());
                }
                let notice = result
                    .err()
                    .map(|error| notice!(m::discard_error, error = error => detail));
                if app.open_request_current(id, cx) {
                    if let Some(project) = project {
                        app.load_project(id, project, None, notice, window, cx);
                        return;
                    }
                    app.document.clear_request();
                    app.document.status = notice;
                    app.scan_recording_recovery(window, cx);
                    cx.notify();
                } else if project.is_none() && app.document.busy.is_none() {
                    app.scan_recording_recovery(window, cx);
                }
            })
            .ok();
        }));
    }

    fn load_untitled_recovery(
        &mut self,
        id: RequestId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let load = cx.background_spawn(async move {
            let result = storage::read_project(&path)
                .and_then(|file| file.open(None, |p| check_file(p).ok()));
            (path, result)
        });
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let (path, result) = load.await;
            view.update_in(cx, |app, window, cx| {
                if !app.open_request_current(id, cx) {
                    if app.document.busy.is_none() {
                        app.document.protected_recovery.insert(path);
                        app.scan_recording_recovery(window, cx);
                    }
                    return;
                }
                match result {
                    Ok(mut session) => {
                        session.mark_unsaved();
                        app.replace_session(session, None, window, cx);
                        app.scan_recording_recovery(window, cx);
                    }
                    Err(error) => app.quarantine_recovery(
                        id,
                        path,
                        RecoveryFailure::Untitled(error),
                        window,
                        cx,
                    ),
                }
            })
            .ok();
        }));
    }

    pub(super) fn quarantine_recovery(
        &mut self,
        id: RequestId,
        path: PathBuf,
        failure: RecoveryFailure,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Block the slot before queuing the rename, including any debounce
        // that fires while the rename is in flight.
        self.document.protected_recovery.insert(path.clone());
        let rename = self.document.recovery_io(
            move || {
                let bad = path.with_extension(format!("{}.bad", storage::RECOVERY_EXTENSION));
                (fs::rename(&path, bad), path)
            },
            cx,
        );
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let Ok((result, path)) = rename.recv().await else {
                return;
            };
            view.update_in(cx, |app, window, cx| {
                let error = result.err();
                if error.is_none() {
                    app.document.protected_recovery.remove(&path);
                }
                if !app.current(id) {
                    return;
                }
                let failed = error.is_some();
                let description = match &failure {
                    RecoveryFailure::Project(project) => notice!(m::recovery_damaged, name = project_stem(Some(project)).into_owned() => ref),
                    RecoveryFailure::Untitled(error) => {
                        let detail = format!("{error:#}");
                        Notice::formatted(move |locale| m::open_error(locale, m::UNTITLED.in_locale(locale), &detail))
                    }
                };
                let notice = Notice::formatted(move |locale| {
                    m::recovery_move_notice(locale, description.in_locale(locale).to_string(), error.as_ref())
                });
                if !app.open_request_current(id, cx) {
                    if failed {
                        app.document.status = Some(notice);
                    } else if app.session.dirty()
                        && app.document.recovery_path(cx).as_ref() == Some(&path)
                    {
                        app.schedule_autosave(window, cx);
                    }
                    return;
                }
                match failure {
                    RecoveryFailure::Project(project) => {
                        app.load_project(id, project, None, Some(notice), window, cx);
                    }
                    RecoveryFailure::Untitled(_) => {
                        app.document.clear_request();
                        app.document.status = Some(notice);
                        app.scan_recording_recovery(window, cx);
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
    }

    pub(super) fn open_request_current(&mut self, id: RequestId, cx: &mut Context<Self>) -> bool {
        if !self.current(id) {
            return false;
        }
        if self.session.revision() != id.revision {
            self.document.clear_request();
            self.document.status = Some(m::OPEN_CHANGED.into());
            cx.notify();
            return false;
        }
        true
    }
}
