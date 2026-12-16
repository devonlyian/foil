use std::collections::VecDeque;

use foil_audio::recording::{RecordingJournal, RecordingRegistration, RecordingStorageError};
use gpui_kit::component::{
    WindowExt,
    dialog::{DialogButtonProps, DialogEntrance},
};

use super::*;
use crate::{messages::recording as r, recording};

#[derive(Default)]
pub(in crate::document) struct RecordingRecovery {
    pending: VecDeque<Candidate>,
    active: Option<Candidate>,
    archive: Option<PathBuf>,
}

struct Candidate {
    directory: Option<PathBuf>,
    tracks: Vec<String>,
    preserved: Option<String>,
    error: Option<String>,
    registration: Option<RecordingRegistration>,
}

impl Candidate {
    fn inspect(registration: RecordingRegistration) -> Self {
        let (tracks, summary) = recording::inspect(&registration);
        let (preserved, error) = match summary {
            Ok(summary) => (
                Some(r::preserved(
                    summary.common_frames,
                    registration.layout().rate_hz(),
                )),
                None,
            ),
            Err(error) => (None, Some(format!("{error:#}"))),
        };
        Self {
            directory: Some(registration.directory().to_owned()),
            tracks,
            preserved,
            error,
            registration: Some(registration),
        }
    }

    fn scan_error(error: RecordingStorageError) -> Self {
        Self {
            directory: run_directory(&error).map(Path::to_owned),
            tracks: Vec::new(),
            preserved: None,
            error: Some(error.to_string()),
            registration: None,
        }
    }

    fn detail(&self) -> String {
        let mut lines = Vec::new();
        if !self.tracks.is_empty() {
            lines.push(r::tracks(&self.tracks));
            lines.push(
                self.preserved
                    .clone()
                    .unwrap_or_else(|| r::NOT_INSPECTED.to_owned()),
            );
        }
        if let Some(directory) = &self.directory {
            lines.push(r::original_location(directory));
        }
        lines.push(self.error.as_deref().unwrap_or(r::OPEN_COPY).to_owned());
        lines.join("\n\n")
    }
}

fn run_directory(error: &RecordingStorageError) -> Option<&Path> {
    match error {
        RecordingStorageError::Base { path, .. } | RecordingStorageError::Wav { path, .. } => {
            path.parent()
        }
        RecordingStorageError::Io { path, .. } | RecordingStorageError::Invalid { path, .. }
            if path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("track-")) =>
        {
            path.parent()
        }
        _ => None,
    }
}

fn retry_registration(root: PathBuf, directory: &Path) -> anyhow::Result<RecordingRegistration> {
    for result in RecordingJournal::new(root).leftovers() {
        match result {
            Ok(registration) if registration.directory() == directory => return Ok(registration),
            Err(error) if run_directory(&error) == Some(directory) => return Err(error.into()),
            _ => {}
        }
    }
    Err(anyhow::anyhow!(r::NOT_FOUND))
}

impl FoilApp {
    pub(crate) fn recover_live_recording(
        &mut self,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allows_document() || self.exporting() {
            return;
        }
        self.document.recording_recovery.active = Some(Candidate {
            directory: Some(directory),
            tracks: Vec::new(),
            preserved: None,
            error: None,
            registration: None,
        });
        self.request(Next::RecoverRecording, window, cx);
    }

    pub(super) fn scan_recording_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = recovery_dir(cx).map(Path::to_owned) else {
            return;
        };
        let id = self.begin(Busy::Opening);
        self.document.awaiting_user = true;
        let scan = cx.background_spawn(async move {
            let journal = RecordingJournal::new(root);
            let archive = fs::canonicalize(journal.destination_parent(None)).ok();
            let pending = journal
                .leftovers()
                .into_iter()
                .map(|entry| match entry {
                    Ok(registration) => Candidate::inspect(registration),
                    Err(error) => Candidate::scan_error(error),
                })
                .collect();
            (archive, pending)
        });
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let (archive, pending) = scan.await;
            view.update_in(cx, |app, window, cx| {
                if app.current(id) {
                    app.document.clear_request();
                    app.document.recording_recovery.pending = pending;
                    app.document.recording_recovery.archive = archive;
                    app.next_recording_recovery(window, cx);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn next_recording_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.document.recording_recovery.active =
            self.document.recording_recovery.pending.pop_front();
        if self.document.recording_recovery.active.is_some() {
            self.prompt_recording_recovery(window, cx);
        } else {
            self.open_missing_media(window, cx);
        }
    }

    fn prompt_recording_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(candidate) = &self.document.recording_recovery.active else {
            return;
        };
        let is_error = candidate.error.is_some();
        let title = if is_error {
            r::RECOVERY_FAILED
        } else {
            r::RECOVERY_TITLE
        };
        let label = if is_error { r::RETRY } else { r::RECOVER };
        let detail = SharedString::from(candidate.detail());
        let (answer, response) = async_channel::bounded(1);
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let accept = answer.clone();
            let later = answer.clone();
            dialog
                .centered()
                .entrance(DialogEntrance::None)
                .title(title)
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(label)
                        .cancel_text(r::LATER),
                )
                .child(
                    div()
                        .id("recording-recovery-detail")
                        .test_support()
                        .aria_label(detail.clone())
                        .min_w_0()
                        .whitespace_normal()
                        .child(detail.clone()),
                )
                .on_ok(move |_, _, _| {
                    accept.try_send(true).ok();
                    true
                })
                .on_cancel(move |_, _, _| {
                    later.try_send(false).ok();
                    true
                })
        });
        self.document.prompt = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = response.recv().await;
            view.update_in(cx, |app, window, cx| {
                app.document.prompt = None;
                if matches!(answer, Ok(true)) {
                    if app
                        .document
                        .recording_recovery
                        .active
                        .as_ref()
                        .is_some_and(|run| run.directory.is_some())
                    {
                        app.request(Next::RecoverRecording, window, cx);
                    } else {
                        app.document.recording_recovery = RecordingRecovery::default();
                        app.scan_recording_recovery(window, cx);
                    }
                } else {
                    app.next_recording_recovery(window, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(in crate::document) fn recording_recovery_failed(
        &mut self,
        error: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(candidate) = &mut self.document.recording_recovery.active {
            candidate.error = Some(error.into());
            self.prompt_recording_recovery(window, cx);
        }
    }

    pub(in crate::document) fn open_recording_recovery(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = recovery_dir(cx).map(Path::to_owned) else {
            return;
        };
        let Some(candidate) = &mut self.document.recording_recovery.active else {
            return;
        };
        let Some(directory) = candidate.directory.clone() else {
            return;
        };
        let registration = candidate.registration.take();
        let protected =
            untitled_recovery(cx).filter(|path| self.document.protected_recovery.contains(path));
        let id = self.begin(Busy::RecoveringRecording);
        let dialog = window.open_dialog(cx, |dialog, _, _| {
            dialog
                .title(r::RECOVERING)
                .centered()
                .entrance(DialogEntrance::None)
                .close_button(false)
                .overlay_closable(false)
                .keyboard(false)
        });
        let load = cx.background_spawn(async move {
            let prepared = (|| {
                if let Some(path) = &protected {
                    anyhow::ensure!(
                        matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound),
                        "{}\n{}", r::SNAPSHOT_PROTECTED, path.display()
                    );
                }
                let registration = match registration {
                    Some(registration) => registration,
                    None => retry_registration(root, &directory)?,
                };
                recording::recover(registration)
            })();
            (prepared, protected)
        });
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let (prepared, protected) = load.await;
            let Ok(persist) = view.update_in(cx, |app, window, cx| {
                if !app.current(id) {
                    window.close_dialog_by_id(dialog, cx);
                    return None;
                }
                let prepared = if app.session.revision() == id.revision {
                    prepared
                } else {
                    Err(anyhow::anyhow!(r::CHANGED))
                };
                match prepared.and_then(|(session, snapshot, registration)| {
                    if let Some(path) = protected {
                        app.document.protected_recovery.remove(&path);
                    }
                    let persist = app
                        .document
                        .persist_recording_snapshot(snapshot, None, registration, cx)
                        .map_err(|error| anyhow::anyhow!("{error}"))?;
                    Ok((session, persist))
                }) {
                    Ok(persist) => Some(persist),
                    Err(error) => {
                        window.close_dialog_by_id(dialog, cx);
                        app.document.clear_request();
                        app.recording_recovery_failed(format!("{error:#}"), window, cx);
                        cx.notify();
                        None
                    }
                }
            }) else {
                return;
            };
            let Some((session, persist)) = persist else {
                return;
            };
            let Ok(result) = persist.recv().await else {
                return;
            };
            view.update_in(cx, |app, window, cx| {
                window.close_dialog_by_id(dialog, cx);
                if !app.current(id) {
                    return;
                }
                app.document.clear_request();
                match result {
                    Ok(()) if app.session.revision() == id.revision => {
                        app.install_recording_recovery(session, window, cx);
                    }
                    Ok(()) => app.recording_recovery_failed(r::CHANGED, window, cx),
                    Err(error) => {
                        if matches!(error, RecordingSnapshotFailure::Write(_))
                            && app.session.dirty()
                        {
                            app.schedule_autosave(window, cx);
                        }
                        app.recording_recovery_failed(error.to_string(), window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn install_recording_recovery(
        &mut self,
        session: Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The outgoing Untitled recovery was atomically replaced by the new snapshot.
        // A saved document uses a different file; discard it only once recovery is durable.
        let cleanup = if self.document.path.is_some() && self.session.dirty() {
            self.discard_recovery(cx)
        } else {
            None
        };
        self.replace_session(session, None, window, cx);
        if let Some(cleanup) = cleanup {
            let id = self.begin(Busy::Opening);
            self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
                let error = cleanup.recv().await.ok().and_then(Result::err);
                view.update_in(cx, |app, window, cx| {
                    if app.current(id) {
                        app.document.clear_request();
                        if let Some(error) = error {
                            app.document.status = Some(m::discard_error(&error).into());
                        }
                        app.next_recording_recovery(window, cx);
                        cx.notify();
                    }
                })
                .ok();
            }));
        } else {
            self.next_recording_recovery(window, cx);
        }
    }

    pub(in crate::document) fn recording_archive(&self, cx: &App) -> Option<PathBuf> {
        let configured = recovery_dir(cx)?.join("recordings");
        let archive = self
            .document
            .recording_recovery
            .archive
            .as_deref()
            .unwrap_or(&configured);
        self.session
            .takes()
            .iter()
            .filter(|take| take.kind() == TakeKind::Recorded)
            .filter_map(|take| self.session.media(take.media()))
            .any(|media| media.fingerprint().path().starts_with(archive))
            .then(|| archive.to_owned())
    }
}
