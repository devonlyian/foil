use foil_project::session::{
    MAX_SOURCE_TRACKS,
    midi::{
        MidiEdit,
        smf::{Conductor, MidiImport, read_smf_file},
    },
    timing::TimingEdit,
};
use gpui_kit::component::checkbox::Checkbox;

use super::*;
use crate::messages::{Locale, midi_file as midi};

pub(super) struct MidiPlacement {
    files: Vec<MidiFile>,
    pulse: u64,
    /// The one file whose conductor replaces the song's tempo, meters and markers.
    timing: Option<usize>,
}

struct MidiFile {
    path: PathBuf,
    data: MidiImport,
}

impl MidiPlacement {
    fn conductor(&self) -> Option<&Conductor> {
        self.files[self.timing?].data.conductor().ok().flatten()
    }

    fn track_count(&self) -> usize {
        self.files
            .iter()
            .map(|file| file.data.summary().track_count)
            .sum()
    }

    /// A conductor-only file adds nothing unless its timing is chosen.
    fn can_confirm(&self) -> bool {
        self.timing.is_some() || self.track_count() > 0
    }
}

impl FoilApp {
    pub(super) fn check_midi_import(
        &mut self,
        paths: Vec<PathBuf>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some((request, stage)) = &mut self.import.pending else {
            return;
        };
        *stage = ImportStage::CheckingMidi;
        let id = request.id;
        let cancel = Arc::clone(&request.cancel);
        let root = request.local_root.clone();
        let work = cx.background_spawn(async move {
            let mut files = Vec::new();
            let mut tracks = 0;
            for path in paths {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(Vec::new());
                }
                let data = match check_drop_path(&path, root.as_deref())
                    .map_err(foil_project::session::midi::smf::MidiFileError::from)
                    .and_then(|()| read_smf_file(&path))
                {
                    Ok(data) => data,
                    Err(error) => {
                        return Err(Notice::formatted(move |locale| {
                            midi::file_error(locale, midi::IMPORT_FAILED, &path, &error)
                        }));
                    }
                };
                tracks += data.summary().track_count;
                if tracks > MAX_SOURCE_TRACKS {
                    return Err(Notice::formatted(move |locale| {
                        midi::track_limit(locale, tracks, MAX_SOURCE_TRACKS)
                    }));
                }
                files.push(MidiFile { path, data });
            }
            Ok(files)
        });
        self.import.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            view.update_in(cx, |app, window, cx| {
                app.finish_midi_probe(id, result, window, cx)
            })
            .ok();
        }));
        cx.notify();
    }

    fn finish_midi_probe(
        &mut self,
        id: RequestId,
        result: Result<Vec<MidiFile>, Notice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.current_request(id) {
            return;
        }
        self.import.task = None;
        let Some((request, _)) = &self.import.pending else {
            return;
        };
        let placement = result.and_then(|files| {
            if files.is_empty() {
                return Err(midi::IMPORT_FAILED.into());
            }
            let used = self
                .session
                .channels()
                .iter()
                .filter(|track| track.id().is_source())
                .count();
            let required = used
                + files
                    .iter()
                    .map(|file| file.data.summary().track_count)
                    .sum::<usize>();
            if required > MAX_SOURCE_TRACKS {
                return Err(Notice::formatted(move |locale| {
                    midi::track_limit(locale, required, MAX_SOURCE_TRACKS)
                }));
            }
            let map = self.session.tempo();
            let pulse = map
                .time_at(request.target.beat)
                .and_then(|time| map.pulse_at(time))
                .map_err(|error| notice!(m::position_error, error = error => detail))?;
            let timing = (files.len() == 1
                && self.session.has_empty_timing()
                && matches!(files[0].data.conductor(), Ok(Some(_))))
            .then_some(0);
            Ok(MidiPlacement {
                files,
                pulse,
                timing,
            })
        });
        match placement {
            Ok(dialog) => {
                if let Some((request, stage)) = &mut self.import.pending {
                    request.restore = request
                        .trigger
                        .take()
                        .or_else(|| window.focused(cx))
                        .or_else(|| Some(self.focus.clone()));
                    *stage = ImportStage::PlacingMidi(dialog);
                    self.import.trap.focus(window, cx);
                }
            }
            Err(error) => {
                self.import.pending = None;
                self.import.status = vec![error];
            }
        }
        cx.notify();
    }

    pub(super) fn confirm_midi_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((request, ImportStage::PlacingMidi(dialog))) = &self.import.pending else {
            return;
        };
        if !dialog.can_confirm() {
            return;
        }
        if !self.current_request(request.id) {
            self.cancel_import_for_edit(window, cx);
            cx.notify();
            return;
        }
        let Some((request, ImportStage::PlacingMidi(dialog))) = self.import.pending.take() else {
            return;
        };
        RequestFocus(request.restore).restore(&self.focus, window, cx);
        // Appending consumes the files, so the chosen conductor is copied out first.
        let conductor = dialog.conductor().cloned();
        let mut ops = Vec::new();
        for file in dialog.files {
            let stem = file.path.file_stem().map(|stem| stem.to_string_lossy());
            file.data.append_tracks(
                dialog.pulse,
                stem.as_deref().unwrap_or_else(|| midi::FILENAME.text(cx)),
                &mut ops,
            );
        }
        let command = match conductor {
            Some(conductor) => match TimingEdit::import_midi(&self.session, &conductor, ops) {
                Ok(edit) => Command::Timing(Box::new(edit)),
                Err(error) => {
                    self.import_failed(error);
                    cx.notify();
                    return;
                }
            },
            None => Command::Midi(MidiEdit::new(&self.session, ops)),
        };
        self.execute(command, window, cx);
    }

    pub(super) fn midi_import_overlay(
        &self,
        dialog: &MidiPlacement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let locale = Locale::get(cx);
        let map = dialog
            .conductor()
            .map_or_else(|| self.session.tempo(), Conductor::tempo);
        let summary = midi::target(
            locale,
            dialog.track_count() > 0,
            dialog.timing.is_some(),
            map,
            dialog.pulse,
        );
        let replaced_tracks =
            (dialog.timing.is_some() && !self.session.has_empty_timing()).then(|| {
                self.session
                    .channels()
                    .iter()
                    .filter(|track| track.id().is_source())
                    .count()
            });
        let single = dialog.files.len() == 1;
        let files = dialog.files.iter().enumerate().map(|(ix, file)| {
            let summary = file.data.summary();
            let id = |name: &'static str| {
                if single {
                    ElementId::from(name)
                } else {
                    ElementId::from((name, ix))
                }
            };
            let timing = match file.data.conductor() {
                Ok(None) => None,
                Ok(Some(conductor)) => Some(
                    column()
                        .gap_1()
                        .child(div().child(midi::timing_counts(
                            locale,
                            conductor.tempo().points().len() - 1,
                            conductor.tempo().meters().len() - 1,
                            conductor.markers().items().len(),
                        )))
                        .child(
                            Checkbox::new(id("midi-timing"))
                                .label(midi::USE_TIMING.text(cx))
                                .checked(dialog.timing == Some(ix))
                                .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                                    if let Some((_, ImportStage::PlacingMidi(dialog))) =
                                        &mut app.import.pending
                                    {
                                        dialog.timing = checked.then_some(ix);
                                        cx.notify();
                                    }
                                })),
                        )
                        .into_any_element(),
                ),
                Err(error) => {
                    let reason = midi::timing_error(locale, error);
                    Some(
                        div()
                            .id(id("midi-timing-unsupported"))
                            .test_support()
                            .role(Role::Alert)
                            .aria_label(reason.clone())
                            .child(reason)
                            .into_any_element(),
                    )
                }
            };
            column()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(m::file_name(&file.path)),
                )
                .child(div().child(midi::counts(locale, summary)))
                .children(timing)
                .children(midi::ignored(locale, summary).map(|note| div().child(note)))
                .children(midi::repaired(locale, summary).map(|note| div().child(note)))
        });
        import_backdrop(p)
            .child(
                import_card(p)
                    .key_context("FoilImport")
                    .focus_trap("midi-import-dialog", &self.import.trap)
                    .on_action(cx.listener(|app, _: &ConfirmImport, window, cx| {
                        if app.import.trap.is_focused(window) {
                            app.confirm_midi_import(window, cx);
                        } else {
                            cx.propagate();
                        }
                    }))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(midi::IMPORT_TITLE.text(cx)),
                    )
                    .child(
                        div()
                            .id("midi-import-summary")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(summary.clone())
                            .text_color(p.secondary)
                            .child(summary),
                    )
                    .child(
                        column()
                            .max_h_48()
                            .gap_3()
                            .text_color(p.secondary)
                            .children(files)
                            .overflow_y_scrollbar()
                            .id("midi-import-files"),
                    )
                    .children(replaced_tracks.map(|tracks| {
                        let warning = midi::replace_timing(locale, tracks);
                        div()
                            .id("midi-timing-replace")
                            .test_support()
                            .role(Role::Alert)
                            .aria_label(warning.clone())
                            .child(warning)
                    }))
                    .child(
                        row()
                            .justify_end()
                            .gap_2()
                            .child(button("cancel-midi-import", m::CANCEL.text(cx)).on_click(
                                cx.listener(|app, _, window, cx| {
                                    app.cancel_import(window, cx);
                                }),
                            ))
                            .child(
                                button(
                                    "confirm-midi-import",
                                    if replaced_tracks.is_some() {
                                        midi::REPLACE_AND_IMPORT.text(cx)
                                    } else {
                                        m::IMPORT.text(cx)
                                    },
                                )
                                .primary()
                                .disabled(!dialog.can_confirm())
                                .on_click(cx.listener(
                                    |app, _, window, cx| {
                                        app.confirm_midi_import(window, cx);
                                    },
                                )),
                            ),
                    ),
            )
            .into_any_element()
    }
}
