use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    time::SystemTime,
};

use foil_project::session::{
    Material,
    midi::smf::{MAX_SMF_BYTES, MidiExport, MidiFileError, is_midi_path},
};
use same_file::Handle;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use super::*;
use crate::messages::{Locale, display_path, midi_file as midi};

#[derive(Default)]
struct ProtectedPaths {
    files: Vec<PathBuf>,
    directories: Vec<PathBuf>,
}

#[derive(Debug)]
enum DestinationError {
    Collision,
    Changed,
    NotMidi,
    File(MidiFileError),
}

impl From<io::Error> for DestinationError {
    fn from(value: io::Error) -> Self {
        Self::File(value.into())
    }
}

impl From<MidiFileError> for DestinationError {
    fn from(value: MidiFileError) -> Self {
        Self::File(value)
    }
}

impl DestinationError {
    fn notice(self, path: PathBuf) -> Notice {
        Notice::formatted(move |locale| {
            if let Self::File(error) = &self {
                return midi::file_error(locale, midi::EXPORT_FAILED, &path, error);
            }
            let message = match self {
                Self::Collision => midi::COLLISION,
                Self::Changed => midi::TARGET_CHANGED,
                Self::NotMidi => midi::NOT_MIDI,
                Self::File(_) => unreachable!(),
            };
            format!("{}\n{}", message.in_locale(locale), display_path(&path))
        })
    }
}

#[derive(PartialEq, Eq)]
struct ExistingFile {
    handle: Handle,
    modified: SystemTime,
    sha256: [u8; 32],
}

struct Destination {
    path: PathBuf,
    previous: Option<ExistingFile>,
    protected: ProtectedPaths,
}

struct Staged {
    temp: NamedTempFile,
    destination: Destination,
}

fn canonical_leaf(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing file name"))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(parent.canonicalize()?.join(name))
}

fn existing_file(
    path: &Path,
    protected: &ProtectedPaths,
) -> Result<Option<ExistingFile>, DestinationError> {
    if protected.directories.iter().any(|dir| {
        path.starts_with(dir) || dir.canonicalize().is_ok_and(|dir| path.starts_with(dir))
    }) {
        return Err(DestinationError::Collision);
    }
    if protected
        .files
        .iter()
        .any(|file| file == path || canonical_leaf(file).is_ok_and(|file| file == path))
    {
        return Err(DestinationError::Collision);
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Err(if metadata.is_symlink() {
            DestinationError::Collision
        } else {
            DestinationError::NotMidi
        });
    }
    let handle = Handle::from_path(path)?;
    for file in &protected.files {
        match Handle::from_path(file) {
            Ok(source) if source == handle => return Err(DestinationError::Collision),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    if metadata.len() > MAX_SMF_BYTES as u64 {
        return Err(MidiFileError::TooLarge.into());
    }
    let mut read = BufReader::new(handle.as_file()).take(MAX_SMF_BYTES as u64 + 1);
    let mut header = [0; 4];
    let mut hash = Sha256::new();
    match read.read_exact(&mut header) {
        Ok(()) if &header == b"MThd" => hash.update(header),
        Ok(()) => return Err(DestinationError::NotMidi),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(DestinationError::NotMidi);
        }
        Err(error) => return Err(error.into()),
    }
    loop {
        let bytes = read.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        hash.update(bytes);
        let count = bytes.len();
        read.consume(count);
    }
    if read.limit() == 0 {
        return Err(MidiFileError::TooLarge.into());
    }
    let modified = metadata.modified()?;
    let after = handle.as_file().metadata()?;
    if after.modified()? != modified || after.len() != metadata.len() {
        return Err(DestinationError::Changed);
    }
    Ok(Some(ExistingFile {
        handle,
        modified,
        sha256: hash.finalize().into(),
    }))
}

impl Destination {
    fn inspect(mut path: PathBuf, protected: ProtectedPaths) -> Result<Self, DestinationError> {
        if path.extension().is_none() {
            path.as_mut_os_string().push(".mid");
        }
        let path = canonical_leaf(&path)?;
        let previous = existing_file(&path, &protected)?;
        if !is_midi_path(&path) {
            return Err(MidiFileError::Extension.into());
        }
        Ok(Self {
            path,
            previous,
            protected,
        })
    }

    fn stage(
        self,
        write: impl FnOnce(&mut File) -> Result<(), MidiFileError>,
    ) -> Result<Staged, DestinationError> {
        let parent = self
            .path
            .parent()
            .expect("canonical destination has a parent");
        let mut temp = tempfile::Builder::new()
            .prefix(".foil-midi-")
            .tempfile_in(parent)?;
        write(temp.as_file_mut())?;
        temp.as_file().sync_all()?;
        Ok(Staged {
            temp,
            destination: self,
        })
    }
}

impl Staged {
    fn publish(self) -> Result<(), DestinationError> {
        let Destination {
            path,
            previous,
            protected,
        } = self.destination;
        if let Some(previous) = previous {
            // Confirmed overwrite applies to the exact bytes/identity shown before the prompt.
            if canonical_leaf(&path)? != path
                || existing_file(&path, &protected)?.as_ref() != Some(&previous)
            {
                return Err(DestinationError::Changed);
            }
            // Keep the original handle through the identity check, but close it
            // before persisting: Windows cannot replace an open destination here.
            drop(previous);
            self.temp.persist(&path).map_err(|error| error.error)?;
        } else {
            if canonical_leaf(&path)? != path {
                return Err(DestinationError::Changed);
            }
            self.temp.persist_noclobber(&path).map_err(|error| {
                if error.error.kind() == io::ErrorKind::AlreadyExists {
                    DestinationError::Changed
                } else {
                    error.error.into()
                }
            })?;
        }
        Ok(())
    }
}

impl FoilApp {
    pub(crate) fn allows_midi_export(&self) -> bool {
        self.allows_document() && !self.exporting() && self.session.clips().iter().any(|clip| {
            matches!(clip.material(), Material::Midi(phrase) if !phrase.notes().is_empty() || !phrase.cc().is_empty())
        })
    }

    pub(in crate::document) fn midi_export_stage(&self) -> Option<MidiExportStage> {
        match self.document.busy {
            Some(Busy::ExportingMidi(stage)) => Some(stage),
            _ => None,
        }
    }

    pub(crate) fn can_cancel_export(&self) -> bool {
        self.midi_export_stage().is_some_and(|stage| {
            stage != MidiExportStage::Publishing && !self.document.awaiting_user
        }) || self
            .document
            .export
            .running
            .as_ref()
            .is_some_and(|run| !run.canceling.load(super::Relaxed))
    }

    pub(in crate::document) fn cancel_midi_export(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .midi_export_stage()
            .is_none_or(|stage| stage == MidiExportStage::Publishing)
        {
            return false;
        }
        self.document.clear_request();
        self.document.export.outcome = Some(Outcome::Finished(m::EXPORT_CANCELED.into()));
        cx.notify();
        true
    }

    fn midi_export_step(
        &mut self,
        id: RequestId,
        stage: MidiExportStage,
        awaiting_user: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.current(id) {
            return false;
        }
        if self.session.revision() != id.revision {
            self.finish_midi_export(id, Some(Outcome::Failed(midi::EXPORT_STALE.into())), cx);
            return false;
        }
        self.document.busy = Some(Busy::ExportingMidi(stage));
        self.document.awaiting_user = awaiting_user;
        cx.notify();
        true
    }

    fn finish_midi_export(
        &mut self,
        id: RequestId,
        outcome: Option<Outcome>,
        cx: &mut Context<Self>,
    ) {
        if self.current(id) {
            self.document.clear_request();
            self.document.export.outcome = if self.session.revision() != id.revision {
                Some(Outcome::Failed(midi::EXPORT_STALE.into()))
            } else {
                outcome
            };
            cx.notify();
        }
    }

    pub(crate) fn open_midi_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) || !self.allows_midi_export() {
            return;
        }
        self.after_plugin_flush(window, cx, |app, result, window, cx| match result {
            Ok(()) if app.allows_midi_export() => app.open_midi_export_after_flush(window, cx),
            Ok(()) => {}
            Err(error) => {
                app.document.export.outcome = Some(Outcome::Failed(error));
                cx.notify();
            }
        });
    }

    fn open_midi_export_after_flush(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let suggested = format!("{}.mid", self.project_name());
        let dir = self
            .document
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(dirs::document_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let data = match MidiExport::prepare(&self.session) {
            Ok(data) => data,
            Err(error) => {
                self.document.export.outcome =
                    Some(Outcome::Failed(Notice::formatted(move |locale| {
                        midi::file_error(locale, midi::EXPORT_FAILED, Path::new(&suggested), &error)
                    })));
                cx.notify();
                return;
            }
        };
        let protected = ProtectedPaths {
            files: self
                .session
                .media_sources()
                .iter()
                .map(|media| media.fingerprint().path().to_owned())
                .chain(self.document.path.iter().cloned())
                .chain(self.document.recovery_path(cx))
                .chain(self.document.protected_recovery.iter().cloned())
                .collect(),
            directories: cx
                .try_global::<RecoveryDir>()
                .and_then(|root| root.0.clone())
                .into_iter()
                .chain(self.recording_archive(cx))
                .collect(),
        };
        let stepped = data.has_tempo_curves();
        let id = self.begin(Busy::ExportingMidi(MidiExportStage::Checking));
        self.document.awaiting_user = true;
        self.document.export.outcome = None;
        let selected = cx.prompt_for_new_path(&dir, Some(&suggested));
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let path = match selected.await {
                Ok(Ok(Some(path))) => path,
                selected => {
                    let message = match selected {
                        Ok(Ok(_)) => None,
                        Ok(Err(error)) => Some(notice!(m::picker_error, error = error => detail)),
                        Err(_) => Some(m::PICKER_LOST.into()),
                    };
                    view.update_in(cx, |app, _, cx| {
                        app.finish_midi_export(id, message.map(Outcome::Failed), cx)
                    })
                    .ok();
                    return;
                }
            };
            if !view
                .update_in(cx, |app, _, cx| {
                    app.midi_export_step(id, MidiExportStage::Checking, false, cx)
                })
                .unwrap_or(false)
            {
                return;
            }
            let chosen = path.clone();
            let target = cx
                .background_spawn(async move { Destination::inspect(chosen, protected) })
                .await;
            let target = match target {
                Ok(target) => target,
                Err(error) => {
                    view.update_in(cx, |app, _, cx| {
                        app.finish_midi_export(id, Some(Outcome::Failed(error.notice(path))), cx)
                    })
                    .ok();
                    return;
                }
            };
            if target.previous.is_some() {
                let prompt = view
                    .update_in(cx, |app, window, cx| {
                        if !app.midi_export_step(id, MidiExportStage::Checking, true, cx) {
                            return None;
                        }
                        let mut detail = format!(
                            "{}\n{}",
                            midi::REPLACE_DETAIL.text(cx),
                            display_path(&target.path)
                        );
                        if stepped {
                            detail.push('\n');
                            detail.push_str(midi::CURVES_STEPPED.text(cx));
                        }
                        Some(window.prompt(
                            PromptLevel::Warning,
                            &midi::replace_title(Locale::get(cx), &target.path),
                            Some(&detail),
                            &[
                                PromptButton::new(midi::REPLACE.text(cx)),
                                PromptButton::cancel(m::CANCEL.text(cx)),
                            ],
                            cx,
                        ))
                    })
                    .ok()
                    .flatten();
                let Some(prompt) = prompt else { return };
                if !matches!(prompt.await, Ok(0)) {
                    view.update_in(cx, |app, _, cx| app.finish_midi_export(id, None, cx))
                        .ok();
                    return;
                }
            }
            if !view
                .update_in(cx, |app, _, cx| {
                    app.midi_export_step(id, MidiExportStage::Writing, false, cx)
                })
                .unwrap_or(false)
            {
                return;
            }
            let path = target.path.clone();
            let staged = cx
                .background_spawn(async move { target.stage(|out| data.write(out)) })
                .await;
            let outcome = match staged {
                Ok(staged) => {
                    if !view
                        .update_in(cx, |app, _, cx| {
                            app.midi_export_step(id, MidiExportStage::Publishing, false, cx)
                        })
                        .unwrap_or(false)
                    {
                        cx.background_spawn(async move { drop(staged) }).detach();
                        return;
                    }
                    match cx.background_spawn(async move { staged.publish() }).await {
                        Ok(()) => Outcome::Finished(Notice::formatted(move |locale| {
                            midi::exported(locale, &path, stepped)
                        })),
                        Err(error) => Outcome::Failed(error.notice(path)),
                    }
                }
                Err(error) => Outcome::Failed(error.notice(path)),
            };
            view.update_in(cx, |app, _, cx| {
                app.finish_midi_export(id, Some(outcome), cx)
            })
            .ok();
        }));
        cx.notify();
    }

    pub(in crate::document) fn midi_export_feedback(
        &self,
        stage: MidiExportStage,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if self.document.awaiting_user {
            return Vec::new();
        }
        let label = match stage {
            MidiExportStage::Checking => midi::CHECK_DESTINATION,
            MidiExportStage::Writing | MidiExportStage::Publishing => midi::WRITING,
        }
        .text(cx);
        let mut items = vec![
            div()
                .id("midi-export-progress")
                .test_support()
                .role(Role::Status)
                .aria_label(label)
                .min_w_0()
                .truncate()
                .text_color(palette(cx).secondary)
                .child(label)
                .into_any_element(),
        ];
        if self.can_cancel_export() {
            items.push(
                if compact {
                    icon_button(
                        "midi-export-cancel",
                        IconName::Close,
                        m::EXPORT_CANCEL.text(cx),
                    )
                } else {
                    button("midi-export-cancel", m::CANCEL.text(cx))
                        .accessibility_label(m::EXPORT_CANCEL.text(cx))
                }
                .flex_none()
                .tab_stop(true)
                .on_click(cx.listener(|app, _, _, cx| app.cancel_export(cx)))
                .into_any_element(),
            );
        }
        items
    }
}

#[cfg(test)]
mod tests;
