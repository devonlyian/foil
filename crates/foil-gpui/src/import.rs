use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use foil_dsp::wav::{SampleFormat, WavInfo, probe};
use foil_project::{
    session::{ChannelId, Command, ImportBatch, PcmFormat, Placement, SourceInfo},
    time::Time,
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{
        Disableable, Selectable,
        button::{Button, ButtonVariants},
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};

use crate::{
    arrange::{FoilApp, button, column, row},
    messages::{Notice, import as m, notice},
    theme::{Palette, palette, unit},
};

mod midi_file;
use midi_file::MidiPlacement;

actions!(
    foil_import,
    [ImportWav, ImportMidi, AddToTrack, ConfirmImport]
);

#[derive(Clone, Copy)]
enum Picker {
    Wav { selected_track: bool },
    Midi,
}

pub(crate) fn bind_keys(cx: &mut App) {
    let import = if cfg!(target_os = "macos") {
        "cmd-i"
    } else {
        "ctrl-i"
    };
    cx.bind_keys([
        KeyBinding::new(import, ImportWav, Some("Foil")),
        KeyBinding::new("enter", ConfirmImport, Some("FoilImport")),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ImportTarget {
    beat: f64,
    channel: Option<ChannelId>,
    sequence_only: bool,
}

impl ImportTarget {
    pub(crate) fn drop_at(beat: f64, channel: Option<ChannelId>) -> Self {
        Self {
            beat,
            channel,
            sequence_only: false,
        }
    }

    pub(crate) fn beat(self) -> f64 {
        self.beat
    }
    pub(crate) fn channel(self) -> Option<ChannelId> {
        self.channel
    }

    pub(crate) fn caption<'a>(
        self,
        session: &'a foil_project::session::Session,
        cx: &App,
    ) -> &'a str {
        self.channel
            .and_then(|id| session.channel(id))
            .map_or(m::NEW_TRACK.text(cx), foil_project::session::Channel::name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RequestId {
    number: u64,
    origin: u64,
    revision: u64,
}

struct Request {
    id: RequestId,
    target: ImportTarget,
    cancel: Arc<AtomicBool>,
    trigger: Option<FocusHandle>,
    restore: Option<FocusHandle>,
}

struct CheckedFile {
    name: String,
    source: SourceInfo,
}

struct PlacementDialog {
    files: Vec<CheckedFile>,
    separate: bool,
}

enum ImportStage {
    Picking,
    Checking,
    CheckingMidi,
    Placing(PlacementDialog),
    PlacingMidi(MidiPlacement),
}

impl ImportStage {
    fn placing(&self) -> bool {
        matches!(self, Self::Placing(_) | Self::PlacingMidi(_))
    }
}

pub(crate) struct ImportState {
    next_request: u64,
    pending: Option<(Request, ImportStage)>,
    task: Option<Task<()>>,
    trap: FocusHandle,
    status: Vec<Notice>,
    details: Option<FocusHandle>,
}

impl ImportState {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            next_request: 0,
            pending: None,
            task: None,
            trap: cx.focus_handle(),
            status: Vec::new(),
            details: None,
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn modal(&self) -> bool {
        self.details.is_some()
            || self
                .pending
                .as_ref()
                .is_some_and(|(request, stage)| stage.placing() && request.restore.is_some())
    }

    pub(crate) fn reset(&mut self) {
        self.cancel();
        self.status.clear();
        self.details = None;
    }

    pub(crate) fn cancel(&mut self) -> Option<RequestFocus> {
        let (request, stage) = self.pending.take()?;
        request.cancel.store(true, Ordering::Relaxed);
        self.task = None;
        Some(RequestFocus(if stage.placing() {
            request.restore
        } else {
            None
        }))
    }
}

impl Drop for ImportState {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(crate) struct RequestFocus(pub(crate) Option<FocusHandle>);

impl RequestFocus {
    pub(crate) fn restore(self, fallback: &FocusHandle, window: &mut Window, cx: &mut App) {
        self.0
            .filter(|focus| focus.is_rendered(window))
            .as_ref()
            .unwrap_or(fallback)
            .focus(window, cx);
    }
}

pub(crate) fn pcm_format(info: WavInfo) -> PcmFormat {
    match info.sample_format {
        SampleFormat::PcmU8 => PcmFormat::U8,
        SampleFormat::PcmI16 => PcmFormat::I16,
        SampleFormat::PcmI24 => PcmFormat::I24,
        SampleFormat::PcmI32 => PcmFormat::I32,
        SampleFormat::Float32 => PcmFormat::F32,
    }
}

pub(crate) fn import_backdrop(p: Palette) -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .bg(p.bg.opacity(0.72))
}

pub(crate) fn import_card(p: Palette) -> Div {
    column()
        .w(unit(460.))
        .max_w_full()
        .p_4()
        .gap_2()
        .rounded_lg()
        .border_1()
        .border_color(p.outline)
        .bg(p.panel)
}

pub(crate) fn check_file(path: &Path) -> anyhow::Result<SourceInfo> {
    let path = path.canonicalize()?;
    let before = path.metadata()?;
    let modified = before.modified()?;
    let info = probe(&path)?;
    let after = path.metadata()?;
    anyhow::ensure!(
        before.len() == info.file_len_bytes
            && after.len() == before.len()
            && after.modified()? == modified,
        "File changed while it was being checked"
    );
    Ok(SourceInfo::new(
        path,
        before.len(),
        modified,
        info.sample_rate_hz,
        info.channels,
        info.frame_count,
        pcm_format(info),
    ))
}

fn check_files(
    paths: Vec<PathBuf>,
    cancelled: &AtomicBool,
) -> Result<Vec<CheckedFile>, Vec<Notice>> {
    let mut files = Vec::with_capacity(paths.len());
    let mut errors = Vec::new();
    for path in paths {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        match check_file(&path) {
            Ok(source) => files.push(CheckedFile {
                name: m::file_name(&path),
                source,
            }),
            Err(error) => errors.push(
                notice!(m::probe_error, captured_path = path => ref, error = error => detail),
            ),
        }
    }
    if errors.is_empty() {
        Ok(files)
    } else {
        Err(errors)
    }
}

impl FoilApp {
    pub(crate) fn allows_import(&self) -> bool {
        !self.session.is_demo()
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
            && !self.document.modal()
    }

    pub(crate) fn import_button(
        &self,
        id: &'static str,
        label: &'static str,
        selected_track: bool,
    ) -> Button {
        button(id, label)
            .disabled(!self.allows_import() || (selected_track && !self.selected.is_source()))
            .on_click(move |_, window, cx| {
                if selected_track {
                    window.dispatch_action(Box::new(AddToTrack), cx);
                } else {
                    window.dispatch_action(Box::new(ImportWav), cx);
                }
            })
    }

    fn start_request(
        &mut self,
        target: ImportTarget,
        stage: ImportStage,
        trigger: Option<FocusHandle>,
    ) -> RequestId {
        let id = RequestId {
            number: self.import.next_request,
            origin: self.session.origin(),
            revision: self.session.revision(),
        };
        self.import.next_request += 1;
        self.import.status.clear();
        self.time.clear_drop_preview();
        let request = Request {
            id,
            target,
            cancel: Arc::new(AtomicBool::new(false)),
            trigger,
            restore: None,
        };
        self.import.pending = Some((request, stage));
        id
    }

    fn current_request(&self, id: RequestId) -> bool {
        self.import.pending.as_ref().is_some_and(|(request, _)| {
            request.id == id
                && id.origin == self.session.origin()
                && id.revision == self.session.revision()
                && request.target.channel.is_none_or(|channel| {
                    channel.is_source() && self.session.channel(channel).is_some()
                })
        })
    }

    pub(crate) fn import_picker(
        &mut self,
        selected_track: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_import_picker(Picker::Wav { selected_track }, window, cx);
    }

    pub(crate) fn midi_import_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_import_picker(Picker::Midi, window, cx);
    }

    fn open_import_picker(&mut self, picker: Picker, window: &mut Window, cx: &mut Context<Self>) {
        let selected_track = matches!(
            picker,
            Picker::Wav {
                selected_track: true
            }
        );
        if self.refuse_during_recording(cx)
            || !self.allows_import()
            || selected_track && !self.selected.is_source()
        {
            return;
        }
        let target = ImportTarget {
            beat: self.transport.beat,
            channel: selected_track.then_some(self.selected),
            sequence_only: selected_track,
        };
        self.cancel_clip_gesture(cx);
        let id = self.start_request(target, ImportStage::Picking, window.focused(cx));
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(
                match picker {
                    Picker::Wav { .. } => m::PICKER,
                    Picker::Midi => crate::messages::midi_file::IMPORT_PICKER,
                }
                .text(cx)
                .into(),
            ),
        });
        self.import.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = paths.await;
            cx.update(|window, cx| {
                view.update(cx, |app, cx| {
                    if !app.current_request(id) {
                        return;
                    }
                    match result {
                        Ok(Ok(Some(paths))) if !paths.is_empty() => match picker {
                            Picker::Wav { .. } => app.check_import(paths, window, cx),
                            Picker::Midi => app.check_midi_import(paths, window, cx),
                        },
                        result => {
                            app.import.cancel();
                            match result {
                                Ok(Ok(_)) => {}
                                Ok(Err(error)) => app
                                    .import
                                    .status
                                    .push(notice!(m::picker_error, error = error => detail)),
                                Err(_) => app.import.status.push(m::PICKER_LOST.into()),
                            }
                            cx.notify();
                        }
                    }
                })
                .ok(); // The original view no longer exists.
            })
            .ok(); // The original window no longer exists.
        }));
        cx.notify();
    }

    pub(crate) fn begin_import(
        &mut self,
        paths: Vec<PathBuf>,
        target: ImportTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || self.refuse_during_recording(cx) || !self.allows_import() {
            return;
        }
        let midi_files = paths
            .iter()
            .filter(|path| foil_project::session::midi::smf::is_midi_path(path))
            .count();
        if midi_files == 0 {
            self.start_request(target, ImportStage::Checking, window.focused(cx));
            self.check_import(paths, window, cx);
        } else if midi_files == paths.len() {
            // SMF tracks are appended as new instruments, never onto the row under the drop.
            self.start_request(
                ImportTarget::drop_at(target.beat, None),
                ImportStage::CheckingMidi,
                window.focused(cx),
            );
            self.check_midi_import(paths, window, cx);
        } else {
            self.import.status = vec![crate::messages::midi_file::MIXED_DROP.into()];
            cx.notify();
        }
    }

    fn check_import(&mut self, paths: Vec<PathBuf>, window: &Window, cx: &mut Context<Self>) {
        let Some((request, stage)) = &mut self.import.pending else {
            return;
        };
        *stage = ImportStage::Checking;
        let id = request.id;
        let cancel = Arc::clone(&request.cancel);
        let check = cx.background_spawn(async move { check_files(paths, &cancel) });
        self.import.task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = check.await;
            cx.update(|window, cx| {
                view.update(cx, |app, cx| app.finish_probe(id, result, window, cx))
                    .ok();
            })
            .ok();
        }));
        cx.notify();
    }

    fn finish_probe(
        &mut self,
        id: RequestId,
        result: Result<Vec<CheckedFile>, Vec<Notice>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.current_request(id) {
            return;
        }
        self.import.task = None;
        let Some((request, stage)) = &mut self.import.pending else {
            return;
        };
        match result {
            Ok(files) => {
                let multiple = files.len() > 1;
                *stage = ImportStage::Placing(PlacementDialog {
                    files,
                    separate: multiple && !request.target.sequence_only,
                });
                if multiple {
                    request.restore = if self.adjustments.editing() || self.mixer.overlay_open() {
                        window.focused(cx)
                    } else {
                        request.trigger.take().or_else(|| window.focused(cx))
                    }
                    .or_else(|| Some(self.focus.clone()));
                    self.import.trap.focus(window, cx);
                    cx.notify();
                } else {
                    self.confirm_import(window, cx);
                }
            }
            Err(errors) => {
                self.import.pending = None;
                self.import.status = errors;
                cx.notify();
            }
        }
    }

    pub(crate) fn confirm_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.import.pending, Some((_, ImportStage::PlacingMidi(_)))) {
            self.confirm_midi_import(window, cx);
            return;
        }
        let Some((request, ImportStage::Placing(_))) = &self.import.pending else {
            return;
        };
        if !self.current_request(request.id) {
            self.cancel_import_for_edit(window, cx);
            return;
        }
        let Some((request, ImportStage::Placing(dialog))) = self.import.pending.take() else {
            return;
        };
        if request.restore.is_some() {
            RequestFocus(request.restore).restore(&self.focus, window, cx);
        }
        let placement = if dialog.separate {
            Placement::SeparateTracks
        } else {
            Placement::Sequence {
                target: request.target.channel,
            }
        };
        match self.session.tempo().time_at(request.target.beat) {
            Ok(at) => {
                let sources = dialog.files.into_iter().map(|file| file.source).collect();
                self.execute(
                    Command::Import(ImportBatch::new(
                        request.id.origin,
                        request.id.revision,
                        sources,
                        at,
                        placement,
                    )),
                    window,
                    cx,
                );
            }
            Err(error) => {
                self.import
                    .status
                    .push(notice!(m::position_error, error = error => detail));
                cx.notify();
            }
        }
    }

    pub(crate) fn cancel_import(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(focus) = self.import.details.take() {
            RequestFocus(Some(focus)).restore(&self.focus, window, cx);
            cx.notify();
            return true;
        }
        let Some(restore) = self.import.cancel() else {
            return false;
        };
        if restore.0.is_some() {
            restore.restore(&self.focus, window, cx);
        }
        cx.notify();
        true
    }

    pub(crate) fn cancel_import_for_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(restore) = self.import.cancel() {
            if restore.0.is_some() {
                restore.restore(&self.focus, window, cx);
            }
            self.import.status = vec![m::EDIT_CANCELLED.into()];
        }
    }

    pub(crate) fn import_failed(&mut self, error: foil_project::session::EditError) {
        self.import.status =
            vec![notice!(crate::messages::clip_edit::edit_error, captured_error = error => ref)];
    }

    pub(crate) fn import_feedback(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = palette(cx);
        let stage = self.import.pending.as_ref().map(|(_, stage)| stage);
        if let Some(ImportStage::Checking | ImportStage::CheckingMidi) = stage {
            let label = if matches!(stage, Some(ImportStage::CheckingMidi)) {
                crate::messages::midi_file::CHECKING
            } else {
                m::CHECKING
            };
            return Some(
                row()
                    .gap_2()
                    .child(
                        div()
                            .id("import-checking")
                            .test_support()
                            .role(Role::Status)
                            .child(label.text(cx)),
                    )
                    .child(
                        button("cancel-import-check", m::CANCEL.text(cx)).on_click(cx.listener(
                            |app, _, w, cx| {
                                app.cancel_import(w, cx);
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
        if self.import.status.is_empty() {
            return None;
        }
        let summary = self.import.status[0].render(cx);
        Some(
            row()
                .min_w_0()
                .gap_2()
                .child(
                    div()
                        .id("import-status")
                        .test_support()
                        .min_w_0()
                        .truncate()
                        .role(Role::Alert)
                        .text_color(p.secondary)
                        .aria_label(summary.clone())
                        .child(summary),
                )
                .child(
                    button("import-details", m::DETAILS.text(cx))
                        .flex_none()
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.import.details =
                                window.focused(cx).or_else(|| Some(app.focus.clone()));
                            app.import.trap.focus(window, cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn import_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.import.details.is_some() {
            let p = palette(cx);
            return Some(
                import_backdrop(p)
                    .child(
                        import_card(p)
                            .focus_trap("import-details-dialog", &self.import.trap)
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(m::DETAILS_TITLE.text(cx)),
                            )
                            .child(
                                column()
                                    .max_h_48()
                                    .gap_2()
                                    .children(
                                        self.import
                                            .status
                                            .iter()
                                            .map(|status| div().child(status.render(cx))),
                                    )
                                    .overflow_y_scrollbar()
                                    .id("import-detail-list"),
                            )
                            .child(row().justify_end().child(
                                button("close-import-details", m::CLOSE.text(cx)).on_click(
                                    cx.listener(|app, _, w, cx| {
                                        app.cancel_import(w, cx);
                                    }),
                                ),
                            )),
                    )
                    .into_any_element(),
            );
        }
        if let Some((request, ImportStage::PlacingMidi(dialog))) = self.import.pending.as_ref() {
            request.restore.as_ref()?;
            return Some(self.midi_import_overlay(dialog, cx));
        }
        let (request, ImportStage::Placing(dialog)) = self.import.pending.as_ref()? else {
            return None;
        };
        request.restore.as_ref()?;
        let tempo = self.session.tempo();
        let at = tempo.time_at(request.target.beat).ok()?;
        let tracks = self
            .session
            .channels()
            .iter()
            .filter(|channel| channel.id().is_source())
            .count();
        let added = if dialog.separate {
            dialog.files.len()
        } else {
            usize::from(request.target.channel.is_none())
        };
        let target = if dialog.separate {
            m::SEPARATE.text(cx)
        } else {
            request.target.caption(&self.session, cx)
        };
        let mut start = at;
        let files = dialog.files.iter().enumerate().map(|(ix, file)| {
            let duration = Time::from_frames(file.source.total_frames(), file.source.rate_hz());
            let end = duration.and_then(|duration| start.checked_add(duration));
            let label = end.map_or_else(
                |_| file.name.clone(),
                |end| {
                    m::placement_file(
                        crate::messages::Locale::get(cx),
                        ix,
                        &file.name,
                        start.seconds(),
                        end.seconds(),
                    )
                },
            );
            if !dialog.separate
                && let Ok(end) = end
            {
                start = end;
            }
            div()
                .id(("import-file-placement", ix))
                .test_support()
                .role(Role::Label)
                .aria_label(label.clone())
                .child(label)
        });
        let summary = m::placement(
            crate::messages::Locale::get(cx),
            target,
            request.target.beat,
            added,
            tracks + added,
        );
        let p = palette(cx);
        Some(
            import_backdrop(p)
                .child(
                    import_card(p)
                        .key_context("FoilImport")
                        .focus_trap("import-placement", &self.import.trap)
                        .on_action(cx.listener(|app, _: &ConfirmImport, w, cx| {
                            if app.import.trap.is_focused(w) {
                                app.confirm_import(w, cx);
                            } else {
                                // Let the focused button handle its own keyboard click.
                                cx.propagate();
                            }
                        }))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m::PLACE_TITLE.text(cx)),
                        )
                        .when(!request.target.sequence_only, |d| {
                            d.child(
                                row().gap_2().children(
                                    [
                                        (true, "import-separate", m::SEPARATE.text(cx)),
                                        (false, "import-sequence", m::SEQUENCE.text(cx)),
                                    ]
                                    .map(
                                        |(separate, id, name)| {
                                            button(id, name)
                                                .selected(dialog.separate == separate)
                                                .on_click(cx.listener(move |app, _, _, cx| {
                                                    if let Some((_, ImportStage::Placing(dialog))) =
                                                        &mut app.import.pending
                                                    {
                                                        dialog.separate = separate;
                                                        cx.notify();
                                                    }
                                                }))
                                        },
                                    ),
                                ),
                            )
                        })
                        .child(
                            div()
                                .id("import-placement-summary")
                                .test_support()
                                .role(Role::Label)
                                .aria_label(summary.clone())
                                .text_color(p.secondary)
                                .child(summary),
                        )
                        .child(
                            column()
                                .max_h_48()
                                .gap_1()
                                .children(files)
                                .overflow_y_scrollbar()
                                .id("import-files"),
                        )
                        .child(
                            row()
                                .justify_end()
                                .gap_2()
                                .child(button("cancel-import", m::CANCEL.text(cx)).on_click(
                                    cx.listener(|app, _, w, cx| {
                                        app.cancel_import(w, cx);
                                    }),
                                ))
                                .child(
                                    button("confirm-import", m::IMPORT.text(cx))
                                        .primary()
                                        .on_click(
                                            cx.listener(|app, _, w, cx| app.confirm_import(w, cx)),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
