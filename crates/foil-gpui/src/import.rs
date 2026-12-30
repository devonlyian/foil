use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use foil_project::{
    session::{ChannelId, Command, ImportBatch, Placement, SourceInfo, timing::AudioTempo},
    time::{TempoRate, Time},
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
mod tempo;
use midi_file::MidiPlacement;
pub(crate) use tempo::{TempoCandidate, tempo_candidates};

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
    local_root: Option<PathBuf>,
    trigger: Option<FocusHandle>,
    restore: Option<FocusHandle>,
}

struct CheckedFile {
    name: String,
    source: SourceInfo,
    /// Read from the file's own metadata.
    tempo: Option<TempoRate>,
    /// Offered for a file new to the song that states no tempo.
    suggestion: Option<Suggestion>,
}

impl CheckedFile {
    /// The file tempo this import supplies; an unapproved guess supplies none.
    fn approved_tempo(&self) -> Option<TempoRate> {
        self.tempo.or_else(|| {
            self.suggestion
                .as_ref()
                .filter(|suggestion| suggestion.approved)
                .map(|suggestion| suggestion.rate)
        })
    }
}

struct Suggestion {
    candidates: Vec<TempoCandidate>,
    index: usize,
    /// Doublings of the shown candidate, negative for halvings.
    octave: i32,
    /// The shown candidate after `octave`.
    rate: TempoRate,
    approved: bool,
}

impl Suggestion {
    fn new(candidates: Vec<TempoCandidate>) -> Option<Self> {
        let rate = candidates.first()?.rate;
        Some(Self {
            candidates,
            index: 0,
            octave: 0,
            rate,
            approved: false,
        })
    }

    /// The shown candidate after `octave` doublings, if that is still a tempo.
    fn rate_at(&self, octave: i32) -> Option<TempoRate> {
        TempoRate::from_bpm(self.candidates[self.index].rate.bpm() * 2_f64.powi(octave)).ok()
    }

    /// Offers another tempo, which needs its own approval.
    fn offer(&mut self, octave: i32, rate: TempoRate) {
        self.octave = octave;
        self.rate = rate;
        self.approved = false;
    }

    fn next(&mut self) {
        self.index = (self.index + 1) % self.candidates.len();
        self.offer(0, self.candidates[self.index].rate);
    }

    /// Takes the guesses for another position, keeping a reading the user picked.
    fn reread(&mut self, candidates: Vec<TempoCandidate>) {
        if candidates.is_empty() || candidates == self.candidates {
            return;
        }
        let bars = self.candidates[self.index].bars;
        let picked = self.index != 0 || self.octave != 0;
        self.index = candidates
            .iter()
            .position(|candidate| picked && candidate.bars == bars)
            .unwrap_or(0);
        self.candidates = candidates;
        match self.rate_at(self.octave) {
            Some(rate) => self.rate = rate,
            None => self.offer(0, self.candidates[self.index].rate),
        }
    }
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
    foil_audio::probe_wav(path).map_err(anyhow::Error::from_boxed)
}

fn check_drop_path(path: &Path, local_root: Option<&Path>) -> io::Result<()> {
    if local_root.is_some_and(|root| path.starts_with(root)) {
        crate::browser::check_local_file(path)?;
    }
    Ok(())
}

fn check_files(
    paths: Vec<PathBuf>,
    local_root: Option<&Path>,
    cancelled: &AtomicBool,
) -> Result<Vec<CheckedFile>, Vec<Notice>> {
    let mut files = Vec::with_capacity(paths.len());
    let mut errors = Vec::new();
    for path in paths {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let checked = check_drop_path(&path, local_root)
            .map_err(anyhow::Error::from)
            .and_then(|()| foil_audio::probe_wav_timing(&path).map_err(anyhow::Error::from_boxed));
        match checked {
            Ok((source, tempo)) => files.push(CheckedFile {
                name: m::file_name(&path),
                source,
                tempo,
                suggestion: None,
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
        self.allows_document() && !self.browser_picker_open()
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
        self.import.cancel();
        let local_root = (!matches!(stage, ImportStage::Picking))
            .then(|| self.browser_root().map(Path::to_path_buf))
            .flatten();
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
            local_root,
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
        let root = request.local_root.clone();
        let check =
            cx.background_spawn(async move { check_files(paths, root.as_deref(), &cancel) });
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
            Ok(mut files) => {
                let map = self.session.tempo();
                let pulse = map
                    .time_at(request.target.beat)
                    .and_then(|at| map.pulse_at(at))
                    .unwrap_or(0); // An unreachable position is reported on submit.
                for ix in 0..files.len() {
                    let (before, rest) = files.split_at_mut(ix);
                    let file = &mut rest[0];
                    let known =
                        self.session.media_sources().iter().any(|media| {
                            !media.is_offline() && *media.fingerprint() == file.source
                        });
                    if known {
                        // A file already in the song keeps the tempo it has there, even none:
                        // the import would ignore another one.
                        file.tempo = None;
                    } else if file.tempo.is_none()
                        // A repeated file takes the tempo approved on its first row.
                        && !before.iter().any(|first| first.source == file.source)
                        && let Ok(length) =
                            Time::from_frames(file.source.total_frames(), file.source.rate_hz())
                    {
                        file.suggestion = Suggestion::new(tempo_candidates(
                            &file.name,
                            length.seconds(),
                            map,
                            pulse,
                        ));
                    }
                }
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
                    self.refresh_suggestions();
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
        let Some((mut request, ImportStage::Placing(dialog))) = self.import.pending.take() else {
            return;
        };
        if let Some(focus) = request.restore.take() {
            RequestFocus(Some(focus)).restore(&self.focus, window, cx);
        }
        match self.import_batch(&request, &dialog) {
            Ok(batch) => {
                self.execute(Command::Import(batch), window, cx);
            }
            Err(notice) => {
                self.import.status.push(notice);
                cx.notify();
            }
        }
    }

    /// The batch both the placement preview and the submit use.
    fn import_batch(
        &self,
        request: &Request,
        dialog: &PlacementDialog,
    ) -> Result<ImportBatch, Notice> {
        let at = self
            .session
            .tempo()
            .time_at(request.target.beat)
            .map_err(|error| notice!(m::position_error, error = error => detail))?;
        let placement = if dialog.separate {
            Placement::SeparateTracks
        } else {
            Placement::Sequence {
                target: request.target.channel,
            }
        };
        let sources = dialog
            .files
            .iter()
            .map(|file| file.source.clone())
            .collect();
        let tempos = dialog
            .files
            .iter()
            .map(CheckedFile::approved_tempo)
            .collect();
        ImportBatch::new(
            request.id.origin,
            request.id.revision,
            sources,
            at,
            placement,
        )
        .with_layers(self.audio_layers())
        .with_tempos(tempos)
        .map_err(
            |error| notice!(crate::messages::clip_edit::edit_error, captured_error = error => ref),
        )
    }

    fn edit_suggestion(
        &mut self,
        ix: usize,
        edit: impl FnOnce(&mut Suggestion),
        cx: &mut Context<Self>,
    ) {
        if let Some((_, ImportStage::Placing(dialog))) = &mut self.import.pending
            && let Some(suggestion) = dialog
                .files
                .get_mut(ix)
                .and_then(|file| file.suggestion.as_mut())
        {
            edit(suggestion);
            self.refresh_suggestions();
            cx.notify();
        }
    }

    /// Reads each unapproved guess where its file would start: in a sequence, at the
    /// projected end of the one before it.
    fn refresh_suggestions(&mut self) {
        let Some((request, ImportStage::Placing(dialog))) = &self.import.pending else {
            return;
        };
        // A batch that cannot be placed keeps the guesses it has.
        let Some(ranges) = self
            .import_batch(request, dialog)
            .ok()
            .and_then(|batch| self.session.import_ranges(&batch).ok())
        else {
            return;
        };
        let map = self.session.tempo();
        let Some((_, ImportStage::Placing(dialog))) = &mut self.import.pending else {
            return;
        };
        for (file, range) in dialog.files.iter_mut().zip(ranges) {
            if let Some(suggestion) = file.suggestion.as_mut().filter(|s| !s.approved)
                && let Ok(pulse) = map.pulse_at(range.start)
                && let Ok(length) =
                    Time::from_frames(file.source.total_frames(), file.source.rate_hz())
            {
                suggestion.reread(tempo_candidates(&file.name, length.seconds(), map, pulse));
            }
        }
    }

    /// `fixed` is whether the file lands on a track that ignores the song tempo.
    fn file_tempo_row(
        &self,
        ix: usize,
        file: &CheckedFile,
        fixed: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = crate::messages::Locale::get(cx);
        let secondary = palette(cx).secondary;
        if let Some(rate) = file.tempo {
            return row().child(
                div()
                    .text_color(secondary)
                    .child(m::metadata_tempo(locale, rate.bpm())),
            );
        }
        let Some(suggestion) = &file.suggestion else {
            return row();
        };
        let bpm = suggestion.rate.bpm();
        // A halved or doubled guess is no longer what the name or the length says.
        let offer = if suggestion.octave == 0 {
            m::use_tempo(locale, bpm, suggestion.candidates[suggestion.index].bars)
        } else {
            m::adjusted_tempo(locale, bpm)
        };
        let scale = |id: &'static str, label: &'static str, step: i32| {
            let octave = suggestion.octave + step;
            let scaled = suggestion.rate_at(octave);
            button((id, ix), label)
                .disabled(scaled.is_none())
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(rate) = scaled {
                        app.edit_suggestion(ix, |s| s.offer(octave, rate), cx);
                    }
                }))
        };
        let halve = scale("import-tempo-half", "½×", -1);
        let double = scale("import-tempo-double", "2×", 1);
        let unknown = if fixed {
            m::UNKNOWN_TEMPO_FIXED
        } else {
            m::UNKNOWN_TEMPO
        }
        .text(cx);
        row()
            .flex_wrap()
            .gap_1()
            .child(
                button(("import-tempo-use", ix), offer)
                    .selected(suggestion.approved)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.edit_suggestion(ix, |s| s.approved = !s.approved, cx);
                    })),
            )
            .child(halve)
            .child(double)
            .when(suggestion.candidates.len() > 1, |d| {
                d.child(
                    button(("import-tempo-next", ix), m::NEXT_TEMPO.text(cx)).on_click(
                        cx.listener(move |app, _, _, cx| {
                            app.edit_suggestion(ix, Suggestion::next, cx);
                        }),
                    ),
                )
            })
            .when(!suggestion.approved, |d| {
                d.child(
                    div()
                        .id(("import-tempo-unknown", ix))
                        .test_support()
                        .role(Role::Label)
                        .aria_label(unknown)
                        .text_color(secondary)
                        .child(unknown),
                )
            })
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
        // New tracks always follow the song; only a chosen track can be fixed.
        let fixed = !dialog.separate
            && request
                .target
                .channel
                .and_then(|id| self.session.channel(id))
                .is_some_and(|channel| channel.tempo_mode() == AudioTempo::Fixed);
        let locale = crate::messages::Locale::get(cx);
        let preview = self.import_batch(request, dialog).and_then(|batch| {
            self.session.import_ranges(&batch).map_err(|error| {
                notice!(crate::messages::clip_edit::edit_error, captured_error = error => ref)
            })
        });
        let (ranges, problem) = match preview {
            Ok(ranges) => (ranges, None),
            Err(problem) => (Vec::new(), Some(problem.render(cx))),
        };
        let files = dialog
            .files
            .iter()
            .enumerate()
            .map(|(ix, file)| {
                let label = ranges.get(ix).map_or_else(
                    || file.name.clone(),
                    |range| {
                        m::placement_file(
                            locale,
                            ix,
                            &file.name,
                            range.start.seconds(),
                            range.end.seconds(),
                        )
                    },
                );
                column()
                    .gap_1()
                    .child(
                        div()
                            .id(("import-file-placement", ix))
                            .test_support()
                            .role(Role::Label)
                            .aria_label(label.clone())
                            .child(label),
                    )
                    .child(self.file_tempo_row(ix, file, fixed, cx))
            })
            .collect::<Vec<_>>();
        let summary = m::placement(
            locale,
            self.session.tempo(),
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
                                                        app.refresh_suggestions();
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
                        .when_some(problem, |d, problem| {
                            d.child(
                                div()
                                    .id("import-placement-error")
                                    .test_support()
                                    .role(Role::Alert)
                                    .aria_label(problem.clone())
                                    .child(problem),
                            )
                        })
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

#[cfg(test)]
mod tests {
    use foil_project::time::{TempoMap, TempoPoint, TempoRate, Transition};

    use super::{Suggestion, tempo_candidates};

    fn guess(seconds: f64, map: &TempoMap) -> Suggestion {
        Suggestion::new(tempo_candidates("Bed.wav", seconds, map, 0)).unwrap()
    }

    fn offered(suggestion: &Suggestion) -> (f64, Option<u8>) {
        let bars = suggestion.candidates[suggestion.index].bars;
        (suggestion.rate.bpm(), bars)
    }

    #[test]
    fn tempo_map_guessed_tempo_needs_approval_again_after_changing_the_guess() {
        let mut suggestion = guess(8., &TempoMap::audio());
        assert!(!suggestion.approved);
        suggestion.approved = true;
        suggestion.next();
        assert!(!suggestion.approved);
    }

    #[test]
    fn tempo_map_review_doubling_back_restores_the_exact_guess() {
        // 4 × 4 × 60 / 7.3 does not halve evenly at nano-BPM precision.
        let mut suggestion = guess(7.3, &TempoMap::audio());
        let first = suggestion.rate;
        for step in [-1, 1] {
            suggestion.approved = true;
            let octave = suggestion.octave + step;
            suggestion.offer(octave, suggestion.rate_at(octave).unwrap());
            assert!(!suggestion.approved);
        }
        assert_eq!(suggestion.rate, first);
        assert_eq!(suggestion.octave, 0);
    }

    #[test]
    fn tempo_map_review_new_position_keeps_only_a_picked_reading() {
        let rate = TempoRate::from_bpm(60.).unwrap();
        let slow = TempoMap::new(
            vec![TempoPoint::new(0, rate, Transition::Hold)],
            TempoMap::audio().meters().to_vec(),
        )
        .unwrap();
        let reread = tempo_candidates("Bed.wav", 8., &slow, 0);

        let mut untouched = guess(8., &TempoMap::audio());
        assert_eq!(offered(&untouched), (120., Some(4)));
        untouched.reread(reread.clone());
        assert_eq!(offered(&untouched), (60., Some(2)));

        let mut picked = guess(8., &TempoMap::audio());
        picked.next();
        picked.next();
        assert_eq!(offered(&picked), (30., Some(1)));
        picked.reread(reread);
        assert_eq!(offered(&picked), (30., Some(1)));
    }
}
