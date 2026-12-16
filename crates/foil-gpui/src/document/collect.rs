use foil_project::session::{Command, EditError, media::MediaRelink};

use super::*;
use crate::messages::import::file_name;

impl FoilApp {
    pub(crate) fn collect_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) || !self.allows_document() {
            return;
        }
        let Some(project_dir) = self.document.path.as_deref().and_then(Path::parent) else {
            return;
        };
        let pending: Vec<_> = self
            .session
            .version_media()
            .filter_map(|source| {
                let path = source.fingerprint().path();
                (!source.is_offline() && !storage::is_collected(project_dir, path))
                    .then(|| (source.id(), source.fingerprint().clone()))
            })
            .collect();
        if pending.is_empty() {
            self.document.status = Some(m::COLLECT_NONE.into());
            cx.notify();
            return;
        }
        let media_dir = Arc::new(project_dir.join(storage::MEDIA_DIR));
        let canceled = Arc::clone(&self.document.canceled);
        let total = pending.len();
        let id = self.begin(Busy::Collecting { done: 0, total });
        self.document.status = None;
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let mut sources = Vec::with_capacity(total);
            let mut copies = std::collections::HashMap::new();
            for (media, before) in pending {
                let media_dir = Arc::clone(&media_dir);
                let canceled = Arc::clone(&canceled);
                let result = if let Some(after) = copies.get(&before) {
                    Ok(foil_project::session::SourceInfo::clone(after))
                } else {
                    let original = before.clone();
                    cx.background_spawn(async move {
                        let path = original.path();
                        let collect = || -> anyhow::Result<_> {
                            let copied = storage::collect_media(path, &media_dir, &canceled)?;
                            if check_file(path)? != original {
                                return Err(StorageError::RecordingChanged(path.to_owned()).into());
                            }
                            check_file(&copied)
                        };
                        collect().map_err(|error| notice!(m::collect_error, file = file_name(path) => ref, error = error => detail))
                    })
                    .await
                };
                match result {
                    Ok(after) => {
                        copies.entry(before.clone()).or_insert_with(|| after.clone());
                        sources.push((media, before, after));
                    }
                    Err(error) => {
                        view.update_in(cx, |app, _, cx| {
                            if app.current(id) {
                                app.document.clear_request();
                                app.document.status = Some(error);
                                cx.notify();
                            }
                        })
                        .ok();
                        return;
                    }
                }
                let progress = view.update_in(cx, |app, _, cx| {
                    if !app.current(id) {
                        return false;
                    }
                    app.document.busy = Some(Busy::Collecting {
                        done: sources.len(),
                        total,
                    });
                    cx.notify();
                    true
                });
                if !matches!(progress, Ok(true)) {
                    return;
                }
            }
            view.update_in(cx, |app, window, cx| {
                if !app.current(id) {
                    return;
                }
                app.document.clear_request();
                if app.session.revision() != id.revision || app.replacing() {
                    app.relink_error(Notice::detail(crate::messages::FAILED, EditError::StaleRelink));
                } else {
                    app.execute(
                        Command::RelinkMedia(MediaRelink::collect(&app.session, sources)),
                        window,
                        cx,
                    );
                    if app.session.revision() != id.revision {
                        // Save is part of the approved collection, even if a
                        // non-document overlay opened during the background copy.
                        app.start_save(false, None, window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}
