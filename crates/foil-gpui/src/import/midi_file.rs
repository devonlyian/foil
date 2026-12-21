use foil_project::{
    session::{
        MAX_SOURCE_TRACKS,
        midi::{
            MidiEdit, MidiOp,
            smf::{MidiImport, read_smf_file},
        },
    },
    time::{MIDI_PPQ, TempoMap},
};

use super::*;
use crate::messages::{Locale, midi_file as midi};

pub(super) struct MidiPlacement {
    files: Vec<MidiFile>,
    pulse: u64,
    tempo: Option<u16>,
}

struct MidiFile {
    path: PathBuf,
    data: MidiImport,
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
            let empty = self.session.clips().is_empty() && self.session.takes().is_empty();
            let tempo = if empty {
                files
                    .iter()
                    .find_map(|file| file.data.summary().first_bpm)
                    .map(u16::try_from)
                    .transpose()
                    .map_err(|_| Notice::from(midi::TEMPO_LIMIT))?
            } else {
                None
            };
            let map = self.session.tempo();
            let pulse = map
                .time_at(request.target.beat)
                .and_then(|time| map.pulse_at(time))
                .map_err(|error| notice!(m::position_error, error = error => detail))?;
            Ok(MidiPlacement {
                files,
                pulse,
                tempo,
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
        let Some((request, ImportStage::PlacingMidi(_))) = &self.import.pending else {
            return;
        };
        if !self.current_request(request.id) {
            self.cancel_import_for_edit(window, cx);
            cx.notify();
            return;
        }
        let Some((request, ImportStage::PlacingMidi(dialog))) = self.import.pending.take() else {
            return;
        };
        RequestFocus(request.restore).restore(&self.focus, window, cx);
        let mut ops = Vec::new();
        if let Some(tempo) = dialog.tempo {
            ops.push(MidiOp::SetTempo(tempo));
        }
        for file in dialog.files {
            let stem = file.path.file_stem().map(|stem| stem.to_string_lossy());
            file.data.append_tracks(
                dialog.pulse,
                stem.as_deref().unwrap_or_else(|| midi::FILENAME.text(cx)),
                &mut ops,
            );
        }
        self.execute(Command::Midi(MidiEdit::new(&self.session, ops)), window, cx);
    }

    pub(super) fn midi_import_overlay(
        &self,
        dialog: &MidiPlacement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let locale = Locale::get(cx);
        let beat = dialog.pulse / MIDI_PPQ;
        let beats_per_bar = u64::from(TempoMap::BEATS_PER_BAR);
        let summary = midi::target(
            locale,
            beat / beats_per_bar + 1,
            beat % beats_per_bar + 1,
            dialog.pulse % MIDI_PPQ,
            dialog.tempo.unwrap_or(self.session.tempo().bpm()),
            dialog.tempo.is_some(),
        );
        let files = dialog.files.iter().map(|file| {
            let summary = file.data.summary();
            let different_timing = summary.varying_tempo
                || summary.varying_meter
                || summary.first_meter.is_some_and(|meter| meter != (4, 2));
            column()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(m::file_name(&file.path)),
                )
                .child(div().child(midi::counts(locale, summary)))
                .child(div().child(midi::file_tempo(locale, summary.first_bpm)))
                .child(div().child(midi::file_meter(locale, summary.first_meter)))
                .when(different_timing, |file| {
                    file.child(div().child(midi::RELATIVE_ONLY.text(cx)))
                })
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
                                button("confirm-midi-import", m::IMPORT.text(cx))
                                    .primary()
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.confirm_midi_import(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}
