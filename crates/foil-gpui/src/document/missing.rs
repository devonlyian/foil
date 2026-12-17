use std::{collections::HashMap, ffi::OsString, fs};

use foil_project::session::{
    Command, EditError, MediaId, MediaSource, SourceInfo,
    media::{MediaRelink, RelinkAction},
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{Disableable, scroll::ScrollableElement},
};

use super::*;
use crate::{
    arrange::{button, column, row},
    import::{RequestFocus, import_backdrop, import_card},
    messages::{display_path, import as import_messages},
};

pub(super) struct MissingDialog {
    restore: Option<FocusHandle>,
    error: Option<Notice>,
}

type Located = Vec<(MediaId, SourceInfo)>;

impl FoilApp {
    fn missing_media(&self) -> impl Iterator<Item = &MediaSource> + Clone {
        self.session
            .media_in_use()
            .filter(|media| media.is_offline())
    }

    pub(crate) fn missing_media_count(&self) -> usize {
        self.missing_media().count()
    }

    pub(crate) fn open_missing_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.document.modal() || self.missing_media().next().is_none() {
            return;
        }
        self.document.missing = Some(MissingDialog {
            restore: window.focused(cx),
            error: None,
        });
        self.document.trap.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_missing_media(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.document.missing.take() else {
            return false;
        };
        if matches!(self.document.busy, Some(Busy::Locating)) {
            self.document.clear_request();
        }
        RequestFocus(dialog.restore).restore(&self.focus, window, cx);
        cx.notify();
        true
    }

    pub(crate) fn missing_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.document.missing.as_ref()?;
        let p = palette(cx);
        let missing = self.missing_media();
        let disabled = !self.allows_locate_media();
        let rows = missing.clone().map(|media| {
            let id = media.id();
            let path = media.fingerprint().path();
            row()
                .gap_2()
                .p_1()
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(import_messages::file_name(path)))
                        .child(
                            div()
                                .truncate()
                                .text_color(p.secondary)
                                .child(display_path(path).to_string()),
                        ),
                )
                .child(
                    button(format!("missing-locate-{}", id.get()), m::LOCATE.text(cx))
                        .disabled(disabled)
                        .on_click(cx.listener(move |app, _, w, cx| app.locate_media(id, w, cx))),
                )
        });
        Some(
            import_backdrop(p)
                .id("missing-media-dialog")
                .role(Role::Dialog)
                .test_support()
                .aria_label(m::MISSING_TITLE.text(cx))
                .child(
                    import_card(p)
                        .focus_trap("missing-media-dialog", &self.document.trap)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m::MISSING_TITLE.text(cx)),
                        )
                        .child(div().text_color(p.secondary).child(m::missing_detail(
                            crate::messages::Locale::get(cx),
                            missing.count(),
                        )))
                        .child(
                            column()
                                .max_h_48()
                                .gap_1()
                                .children(rows)
                                .overflow_y_scrollbar()
                                .id("missing-media-list"),
                        )
                        .when_some(
                            dialog.error.as_ref().map(|error| error.render(cx)),
                            |card, error| {
                                card.child(
                                    div()
                                        .id("missing-media-error")
                                        .role(Role::Alert)
                                        .test_support()
                                        .aria_label(error.clone())
                                        .child(error),
                                )
                            },
                        )
                        .when(
                            matches!(self.document.busy, Some(Busy::Locating))
                                && !self.document.awaiting_user,
                            |card| {
                                card.child(
                                    div()
                                        .id("missing-media-progress")
                                        .role(Role::Status)
                                        .test_support()
                                        .aria_label(m::LOCATING.text(cx))
                                        .child(m::LOCATING.text(cx)),
                                )
                            },
                        )
                        .child(
                            row()
                                .gap_2()
                                .justify_end()
                                .child(
                                    button("missing-search-folder", m::SEARCH_FOLDER.text(cx))
                                        .disabled(disabled)
                                        .on_click(cx.listener(|app, _, w, cx| {
                                            app.search_missing_folder(w, cx)
                                        })),
                                )
                                .child(
                                    button("close-missing-media", import_messages::CLOSE.text(cx))
                                        .on_click(cx.listener(|app, _, w, cx| {
                                            app.close_missing_media(w, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn allows_locate_media(&self) -> bool {
        !self.session.is_demo() && self.document.busy.is_none() && self.document.prompt.is_none()
    }

    pub(crate) fn relink_error(&mut self, error: Notice) {
        if let Some(dialog) = &mut self.document.missing {
            dialog.error = Some(error);
        } else {
            self.document.status = Some(error);
        }
    }

    pub(crate) fn locate_media(
        &mut self,
        media: MediaId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allows_locate_media() {
            return;
        }
        let Some(source) = self.session.media(media).filter(|media| media.is_offline()) else {
            return;
        };
        let prompt = m::locate_picker(
            crate::messages::Locale::get(cx),
            &import_messages::file_name(source.fingerprint().path()),
        );
        self.locate_picker(
            false,
            prompt.into(),
            move |path| {
                check_file(&path)
                    .map(|source| vec![(media, source)])
                    .map_err(|error| notice!(import_messages::probe_error, captured_path = path => ref, error = error => detail))
            },
            window,
            cx,
        );
    }

    fn search_missing_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.allows_locate_media() {
            return;
        }
        let mut targets = HashMap::<OsString, Vec<_>>::new();
        for media in self.missing_media() {
            let info = media.fingerprint();
            if let Some(name) = info.path().file_name() {
                targets
                    .entry(name.to_owned())
                    .or_default()
                    .push((media.id(), AudioShape::from(info)));
            }
        }
        self.locate_picker(
            true,
            m::SEARCH_PICKER.text(cx).into(),
            move |path| {
                let mut found = Vec::new();
                search_folder(&path, 6, &mut 50_000, &mut targets, &mut found);
                Ok(found)
            },
            window,
            cx,
        );
    }

    fn locate_picker(
        &mut self,
        directories: bool,
        prompt: SharedString,
        probe: impl FnOnce(PathBuf) -> Result<Located, Notice> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = &mut self.document.missing {
            dialog.error = None;
        } else {
            self.document.status = None;
        }
        let id = self.begin(Busy::Locating);
        let response = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: Some(prompt),
        });
        self.document.awaiting_user = true;
        self.document.task = Some(cx.spawn_in(window, async move |view, cx| {
            let response = response.await;
            view.update(cx, |app, cx| {
                if app.current(id) {
                    app.document.awaiting_user = false;
                    cx.notify();
                }
            })
            .ok();
            let result = match response {
                Ok(Ok(paths)) => match paths.and_then(|paths| paths.into_iter().next()) {
                    Some(path) => cx
                        .background_spawn(async move { probe(path) })
                        .await
                        .map(Some),
                    None => Ok(None),
                },
                Ok(Err(e)) => Err(notice!(m::picker_error, error = e => detail)),
                Err(_) => Err(m::PICKER_LOST.into()),
            };
            view.update_in(cx, |app, window, cx| {
                if !app.current(id) {
                    return;
                }
                app.document.clear_request();
                match result {
                    Err(error) => app.relink_error(error),
                    Ok(Some(_)) if app.session.revision() != id.revision => {
                        app.relink_error(Notice::detail(crate::messages::FAILED, EditError::StaleRelink));
                    }
                    Ok(Some(sources)) if sources.is_empty() => {
                        app.relink_error(m::NONE_FOUND.into())
                    }
                    Ok(Some(sources)) => {
                        let revision = app.session.revision();
                        app.execute(
                            Command::RelinkMedia(MediaRelink::new(
                                &app.session,
                                RelinkAction::Locate,
                                sources,
                            )),
                            window,
                            cx,
                        );
                        if directories && app.session.revision() != revision && app.document.modal()
                        {
                            app.relink_error(notice!(m::still_missing, count = app.missing_media_count() => copy));
                        }
                    }
                    Ok(None) => {}
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

#[derive(PartialEq, Eq)]
struct AudioShape(u32, u16, u64);

impl From<&SourceInfo> for AudioShape {
    fn from(info: &SourceInfo) -> Self {
        Self(info.rate_hz(), info.channels(), info.total_frames())
    }
}

fn search_folder(
    dir: &Path,
    depth: usize,
    remaining: &mut usize,
    targets: &mut HashMap<OsString, Vec<(MediaId, AudioShape)>>,
    found: &mut Located,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        if *remaining == 0 || targets.is_empty() {
            return;
        }
        *remaining -= 1;
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth > 0 {
                search_folder(&entry.path(), depth - 1, remaining, targets, found);
            }
            continue;
        }
        let name = entry.file_name();
        let Some(group) = targets.get_mut(&name) else {
            continue;
        };
        let path = entry.path();
        if !(kind.is_file() || kind.is_symlink() && path.is_file()) {
            continue;
        }
        let Ok(source) = check_file(&path) else {
            continue;
        };
        let shape = AudioShape::from(&source);
        group.retain(|(id, expected)| {
            if *expected == shape {
                found.push((*id, source.clone()));
                false
            } else {
                true
            }
        });
        if group.is_empty() {
            targets.remove(&name);
        }
    }
}
