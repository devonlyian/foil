//! The dialog that freezes, unfreezes and bounces, and the one render it runs.
//!
//! The worker owns the files until this side applied them, so every way out (cancelling, a
//! replaced song, a closed window) only has to set the token or drop the channel.

use std::{collections::BTreeSet, rc::Rc};

use foil_audio::{PrintError, PrintJob};
use foil_project::session::{
    Channel, ChannelId, ClipId, EditError,
    print::{PrintEdit, PrintKind, PrintPlan, Tail},
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{
        Disableable as _, Sizable as _, button::ButtonVariants as _, checkbox::Checkbox,
        scroll::ScrollableElement as _,
    },
};

use super::*;
use crate::{
    analysis::reveal_focused,
    arrange::{button, column, row},
    import::{RequestFocus, import_backdrop, import_card},
    messages::{Locale, print as pm, recording as rm},
    output::choice_row,
    theme::{BODY_SIZE, unit},
};

/// Room for six and a half tracks: a list that scrolls cuts a row.
const TRACKS_HEIGHT: f32 = 122.;
const DEFAULT_TAIL_SECONDS: u32 = 10;

type Token = Arc<AtomicBool>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrintRequest {
    Freeze,
    Unfreeze,
    Bounce,
    /// The clips of [`PrintDialog::clips`], without anything to choose.
    Selection,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TailKind {
    Off,
    Auto,
    Fixed,
}

#[derive(Default)]
pub(crate) struct PrintState {
    dialog: Option<PrintDialog>,
}

struct PrintDialog {
    request: PrintRequest,
    restore: Option<FocusHandle>,
    /// Origin and revision that the dialog describes.
    song: (u64, u64),
    chosen: BTreeSet<ChannelId>,
    clips: Vec<ClipId>,
    tail: TailKind,
    tail_seconds: u32,
    stage: Stage,
    notice: Option<Notice>,
    scroll: ScrollHandle,
}

enum Stage {
    Choosing,
    /// Open plug-in editors hand in their state.
    Capturing(Token),
    Rendering(Token, u8),
    /// The worker is removing its files.
    Canceling(Token),
}

enum Report {
    Percent(u8),
    /// The files are kept only if the sender is used.
    Finished(Box<PrintEdit>, async_channel::Sender<()>),
}

impl PrintState {
    pub(crate) fn modal(&self) -> bool {
        self.dialog.is_some()
    }

    /// Whether a render started with `token` still waits for its result.
    fn renders(&self, token: &Token) -> bool {
        self.dialog.as_ref().is_some_and(
            |dialog| matches!(&dialog.stage, Stage::Rendering(own, _) if Arc::ptr_eq(own, token)),
        )
    }
}

impl PrintDialog {
    fn tail(&self) -> Tail {
        match self.tail {
            TailKind::Off => Tail::Off,
            TailKind::Auto => Tail::Auto(self.tail_seconds),
            TailKind::Fixed => Tail::Fixed(self.tail_seconds),
        }
    }

    const fn busy(&self) -> bool {
        !matches!(self.stage, Stage::Choosing)
    }

    fn fail(&mut self, notice: impl Into<Notice>) {
        self.stage = Stage::Choosing;
        self.notice = Some(notice.into());
    }
}

impl Drop for PrintDialog {
    fn drop(&mut self) {
        match &self.stage {
            Stage::Choosing => {}
            Stage::Capturing(token) | Stage::Rendering(token, _) | Stage::Canceling(token) => {
                token.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl PrintRequest {
    const fn title(self) -> Message {
        match self {
            Self::Freeze => pm::FREEZE_TITLE,
            Self::Unfreeze => pm::UNFREEZE_TITLE,
            Self::Bounce => pm::BOUNCE_TITLE,
            Self::Selection => pm::BOUNCE_SELECTION,
        }
    }

    const fn start(self) -> Message {
        match self {
            Self::Freeze => pm::FREEZE,
            Self::Unfreeze => pm::UNFREEZE,
            Self::Bounce | Self::Selection => pm::BOUNCE,
        }
    }

    const fn hint(self) -> Option<Message> {
        match self {
            Self::Freeze => Some(pm::FREEZE_HINT),
            Self::Unfreeze => Some(pm::UNFREEZE_HINT),
            Self::Bounce => Some(pm::BOUNCE_HINT),
            Self::Selection => None,
        }
    }

    const fn has_tail(self) -> bool {
        matches!(self, Self::Freeze | Self::Bounce)
    }
}

/// The track that keeps `error` from being applied.
const fn blamed(error: &EditError) -> Option<ChannelId> {
    match error {
        EditError::FrozenTrack(id)
        | EditError::MixedPrintChannels(id)
        | EditError::PrintDependency(id)
        | EditError::SplitPrintSelection(id)
        | EditError::MutedPart(id)
        | EditError::PrintSends(id)
        | EditError::SharedTakes(id)
        | EditError::OfflineOriginal(id) => Some(*id),
        _ => None,
    }
}

fn pick_tail(app: &mut FoilApp, tail: TailKind, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.edit_print_dialog(cx, |dialog| dialog.tail = tail);
}

fn pick_tail_length(app: &mut FoilApp, seconds: u32, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.edit_print_dialog(cx, |dialog| dialog.tail_seconds = seconds);
}

impl FoilApp {
    /// What has to end before anything is rendered or replaced.
    fn print_conflict(&self) -> Option<Message> {
        if self.recording_busy() || self.recording_permission_pending() {
            Some(rm::STOP_FIRST)
        } else if self.transport.playing || self.audition_playing() {
            Some(pm::STOP_PLAYBACK)
        } else if self.monitoring_input() {
            Some(pm::STOP_MONITORING)
        } else if !self.allows_behind_print() || self.exporting() || self.time.gesturing() {
            Some(pm::BUSY)
        } else {
            None
        }
    }

    fn armed_print_track(&self, chosen: &BTreeSet<ChannelId>) -> Option<Notice> {
        let armed = chosen.iter().find(|&&id| {
            self.recording.midi_arm() == Some(id)
                || self
                    .recording
                    .track(id)
                    .is_some_and(|input| input.is_armed())
        })?;
        let track = self.session.channel(*armed)?.name().to_owned();
        Some(notice!(pm::disarm, name = track => ref))
    }

    fn print_refused(&self, error: EditError) -> Notice {
        let track = blamed(&error)
            .and_then(|id| self.session.channel(id))
            .map(|channel| channel.name().to_owned());
        Notice::formatted(move |locale| pm::refused(locale, track.as_deref(), &error))
    }

    /// Why `channel` cannot be chosen.
    fn print_obstacle(&self, request: PrintRequest, channel: &Channel) -> Option<Message> {
        let id = channel.id();
        match request {
            PrintRequest::Freeze if self.session.is_frozen(id) => Some(pm::FROZEN),
            PrintRequest::Unfreeze | PrintRequest::Selection => None,
            PrintRequest::Freeze | PrintRequest::Bounce => {
                let clips = self.session.clips().iter();
                let mut clips = clips.filter(|clip| clip.channel() == id).peekable();
                if clips.peek().is_none() {
                    Some(pm::NO_CLIPS)
                } else {
                    clips.all(|clip| clip.muted()).then_some(pm::ALL_MUTED)
                }
            }
        }
    }

    fn print_candidates(&self, request: PrintRequest) -> impl Iterator<Item = &Channel> {
        self.session.channels().iter().filter(move |channel| {
            channel.id().is_source()
                && (request != PrintRequest::Unfreeze || self.session.is_frozen(channel.id()))
        })
    }

    /// `restore` gets the focus back when the dialog closes without a result.
    pub(crate) fn open_print(
        &mut self,
        request: PrintRequest,
        track: ChannelId,
        restore: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = self
            .print_candidates(request)
            .filter(|channel| {
                channel.id() == track && self.print_obstacle(request, channel).is_none()
            })
            .map(Channel::id)
            .collect();
        self.show_print(request, chosen, Vec::new(), restore, window, cx);
    }

    /// Bounces `clips` right away. The dialog only shows the progress and what went wrong.
    pub(crate) fn bounce_clips(
        &mut self,
        clips: Vec<ClipId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tracks = clips.iter().filter_map(|&id| self.session.clip(id));
        let tracks = tracks.map(|clip| clip.channel()).collect();
        if self.show_print(PrintRequest::Selection, tracks, clips, None, window, cx) {
            self.start_print(window, cx);
        }
    }

    fn show_print(
        &mut self,
        request: PrintRequest,
        chosen: BTreeSet<ChannelId>,
        clips: Vec<ClipId>,
        restore: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.refuse_during_recording(cx) || self.document.modal() {
            return false;
        }
        if let Some(conflict) = self.print_conflict() {
            self.error = Some(conflict.into());
            cx.notify();
            return false;
        }
        self.error = None;
        self.document.print.dialog = Some(PrintDialog {
            request,
            restore: restore.or_else(|| window.focused(cx)),
            song: self.print_song(),
            chosen,
            clips,
            tail: TailKind::Auto,
            tail_seconds: DEFAULT_TAIL_SECONDS,
            stage: Stage::Choosing,
            notice: None,
            scroll: ScrollHandle::new(),
        });
        self.document.trap.focus(window, cx);
        cx.notify();
        true
    }

    fn print_song(&self) -> (u64, u64) {
        (self.session.origin(), self.session.revision())
    }

    fn edit_print_dialog(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut PrintDialog)) {
        if let Some(dialog) = &mut self.document.print.dialog
            && !dialog.busy()
        {
            edit(dialog);
            dialog.notice = None;
            cx.notify();
        }
    }

    /// Closes the dialog, or starts to stop its render. The dialog then closes once the files are
    /// gone.
    pub(crate) fn close_print(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = &mut self.document.print.dialog else {
            return false;
        };
        if matches!(dialog.stage, Stage::Choosing | Stage::Capturing(_)) {
            self.finish_print_dialog(window, cx);
        } else {
            self.stop_print(cx);
        }
        true
    }

    /// Asks a running render to stop, wherever the focus is.
    pub(crate) fn stop_print(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.document.print.dialog else {
            return;
        };
        match &dialog.stage {
            Stage::Choosing | Stage::Canceling(_) => return,
            Stage::Capturing(token) => {
                token.store(true, Ordering::Relaxed);
                dialog.stage = Stage::Choosing;
            }
            Stage::Rendering(token, _) => {
                token.store(true, Ordering::Relaxed);
                dialog.stage = Stage::Canceling(Arc::clone(token));
            }
        }
        dialog.notice = None;
        cx.notify();
    }

    fn finish_print_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut dialog) = self.document.print.dialog.take() {
            RequestFocus(dialog.restore.take()).restore(&self.focus, window, cx);
            cx.notify();
        }
    }

    /// Refuses to close or replace the project while files are being written.
    pub(crate) fn refuse_during_print(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = &mut self.document.print.dialog else {
            return false;
        };
        if !dialog.busy() {
            return false;
        }
        dialog.notice = Some(pm::CLOSE_BLOCKED.into());
        cx.notify();
        true
    }

    fn choose_print_track(&mut self, id: ChannelId, chosen: bool, cx: &mut Context<Self>) {
        self.edit_print_dialog(cx, |dialog| {
            if chosen {
                dialog.chosen.insert(id);
            } else {
                dialog.chosen.remove(&id);
            }
        });
    }

    /// Whether the request may go on, for a dialog that is not busy yet and again for a result.
    fn print_ready(&self, dialog: &PrintDialog) -> Result<(), Notice> {
        if dialog.song != self.print_song() {
            return Err(pm::CHANGED.into());
        }
        if dialog.chosen.is_empty() {
            return Err(pm::CHOOSE_TRACK.into());
        }
        if let Some(conflict) = self.print_conflict() {
            return Err(conflict.into());
        }
        self.armed_print_track(&dialog.chosen).map_or(Ok(()), Err)
    }

    fn start_print(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let song = self.print_song();
        // Nothing was chosen against an older song, so trying again starts from this one.
        if let Some(dialog) = &mut self.document.print.dialog
            && dialog.request == PrintRequest::Selection
            && !dialog.busy()
        {
            dialog.song = song;
        }
        let Some(dialog) = self.document.print.dialog.as_ref().filter(|d| !d.busy()) else {
            return;
        };
        let ready = self.print_ready(dialog);
        let token = Token::default();
        if let Some(dialog) = &mut self.document.print.dialog {
            match ready {
                Ok(()) => {
                    dialog.notice = None;
                    dialog.stage = Stage::Capturing(Arc::clone(&token));
                }
                Err(notice) => dialog.fail(notice),
            }
            cx.notify();
            if !dialog.busy() {
                return;
            }
        }
        self.after_print_flush(window, cx, move |app, flushed, window, cx| {
            if token.load(Ordering::Relaxed) {
                return;
            }
            let song = app.print_song();
            let Some(dialog) = &mut app.document.print.dialog else {
                return;
            };
            dialog.stage = Stage::Choosing;
            // The editors may just have changed the song. Nothing else can behind the dialog.
            dialog.song = song;
            cx.notify();
            match flushed {
                Ok(()) => app.run_print(token, window, cx),
                Err(error) => dialog.fail(error),
            }
        });
    }

    fn run_print(&mut self, token: Token, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &self.document.print.dialog else {
            return;
        };
        let tracks: Vec<_> = dialog.chosen.iter().copied().collect();
        let (session, rate_hz, tail) = (&self.session, self.render_rate(), dialog.tail());
        let whole = |kind| PrintPlan::tracks(session, kind, &tracks, rate_hz, tail);
        let plan = || match dialog.request {
            PrintRequest::Freeze => Some(whole(PrintKind::Freeze)),
            PrintRequest::Bounce => Some(whole(PrintKind::BounceTracks)),
            PrintRequest::Selection => Some(PrintPlan::selection(session, &dialog.clips, rate_hz)),
            PrintRequest::Unfreeze => None,
        };
        let failed = if let Err(notice) = self.print_ready(dialog) {
            notice
        } else if let Some(plan) = plan() {
            match plan {
                Ok(plan) => match recovery::recovery_dir(cx).map(|dir| dir.join("renders")) {
                    Some(root) => {
                        self.render_print(plan, root, token, window, cx);
                        return;
                    }
                    None => rm::NO_RECOVERY_FOLDER.into(),
                },
                Err(error) => self.print_refused(error),
            }
        } else {
            match PrintEdit::unfreeze(&self.session, &tracks) {
                Ok(edit) => {
                    self.apply_print_dialog(edit, window, cx);
                    return;
                }
                Err(error) => self.print_refused(error),
            }
        };
        if let Some(dialog) = &mut self.document.print.dialog {
            dialog.fail(failed);
        }
    }

    fn render_print(
        &mut self,
        plan: PrintPlan,
        root: PathBuf,
        token: Token,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = &mut self.document.print.dialog {
            dialog.stage = Stage::Rendering(Arc::clone(&token), 0);
        }
        let journal = cx
            .try_global::<ExportRecords>()
            .and_then(|records| records.0.clone());
        let (sender, reports) = async_channel::unbounded();
        let (ended, outcome) = async_channel::bounded(1);
        let cancelled = Arc::clone(&token);
        // Detached: a dropped task could stop between writing the files and removing them.
        cx.background_spawn(async move {
            let rendered = PrintJob::prepare(plan).and_then(|job| {
                let mut reported = 0;
                job.run(
                    &root,
                    journal.as_ref(),
                    || cancelled.load(Ordering::Relaxed),
                    |done| {
                        // Once per percent, not once per page.
                        let percent = (done * 100.) as u8;
                        if percent > reported {
                            reported = percent;
                            sender.try_send(Report::Percent(percent)).ok();
                        }
                    },
                )
            });
            let mut printed = match rendered {
                Ok(printed) => printed,
                Err(PrintError::Cancelled) => return,
                Err(error) => {
                    ended
                        .try_send(notice!(pm::failed, error = error => ref))
                        .ok();
                    return;
                }
            };
            let refused = match printed.take_edit() {
                Ok(edit) => {
                    let (accept, accepted) = async_channel::bounded(1);
                    sender
                        .try_send(Report::Finished(Box::new(edit), accept))
                        .ok();
                    // Without a sender left, a dropped receiver also drops the waiting report.
                    drop(sender);
                    if accepted.recv().await.is_ok() {
                        printed.commit();
                    }
                    None
                }
                Err(error) => {
                    drop(sender);
                    Some(Notice::formatted(move |locale| {
                        pm::refused(locale, None, &error)
                    }))
                }
            };
            // Nothing refers to files that were not accepted.
            let failed = match printed.discard() {
                Ok(()) => refused,
                Err(error) => Some(notice!(pm::failed, error = error => ref)),
            };
            if let Some(failed) = failed {
                ended.try_send(failed).ok();
            }
        })
        .detach();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(report) = reports.recv().await {
                let shown = view.update_in(cx, |app, window, cx| match report {
                    Report::Percent(percent) => app.show_print_progress(&token, percent, cx),
                    Report::Finished(edit, accept) => {
                        if app.document.print.renders(&token)
                            && app.apply_print_dialog(*edit, window, cx)
                        {
                            accept.try_send(()).ok();
                        }
                    }
                });
                if shown.is_err() {
                    // The window is gone. Dropping the reports makes the worker clean up.
                    return;
                }
            }
            let failure = outcome.recv().await.ok();
            view.update_in(cx, |app, window, cx| {
                app.end_print(&token, failure, window, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn show_print_progress(&mut self, token: &Token, percent: u8, cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.document.print.dialog
            && let Stage::Rendering(own, shown) = &mut dialog.stage
            && Arc::ptr_eq(own, token)
        {
            *shown = percent;
            cx.notify();
        }
    }

    /// The worker is done, with its files removed unless the song took them.
    fn end_print(
        &mut self,
        token: &Token,
        failure: Option<Notice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = self.document.print.dialog.as_mut().filter(|dialog| {
            matches!(&dialog.stage, Stage::Rendering(own, _) | Stage::Canceling(own)
                if Arc::ptr_eq(own, token))
        });
        cx.notify();
        match (dialog, failure) {
            (Some(dialog), Some(notice)) => dialog.fail(notice),
            (Some(_), None) => self.finish_print_dialog(window, cx),
            // The dialog moved on, but files that could not be removed must not go unnoticed.
            (None, Some(notice)) => self.error = Some(notice),
            (None, None) => {}
        }
    }

    /// Applies `edit` and closes the dialog, or says in the dialog why not.
    fn apply_print_dialog(
        &mut self,
        edit: PrintEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // The dialog is out of the way while the edit updates the view behind it.
        let Some(mut dialog) = self.document.print.dialog.take() else {
            return false;
        };
        let unfreezes = dialog.request == PrintRequest::Unfreeze;
        let track = dialog.chosen.first().copied();
        let failed = match self.print_ready(&dialog) {
            Err(notice) => notice,
            Ok(()) => {
                // The focus moves on to the result, which has not been painted yet.
                self.focus.focus(window, cx);
                if self.apply_print(edit, window, cx) {
                    if unfreezes && let Some(track) = track {
                        self.focus_timeline_channel(track, window, cx);
                    }
                    return true;
                }
                self.document.trap.focus(window, cx);
                self.error.take().unwrap_or_else(|| pm::BUSY.into())
            }
        };
        dialog.fail(failed);
        self.document.print.dialog = Some(dialog);
        cx.notify();
        false
    }

    fn print_track_choices(
        &self,
        dialog: &PrintDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let scroll = dialog.scroll.clone();
        let busy = dialog.busy();
        let rows: Vec<_> = self
            .print_candidates(dialog.request)
            .map(|channel| {
                let id = channel.id();
                let obstacle = self.print_obstacle(dialog.request, channel);
                let edited =
                    dialog.request == PrintRequest::Unfreeze && self.session.keeps_frozen_edits(id);
                let note = obstacle.or_else(|| edited.then_some(pm::EDITED));
                let label = match note {
                    Some(note) => format!("{} · {}", channel.name(), note.text(cx)).into(),
                    None => SharedString::from(channel.shared_name()),
                };
                (id, label, obstacle.is_some())
            })
            .collect();
        let rows: Vec<_> = rows
            .into_iter()
            .map(|(id, label, disabled)| {
                let key = SharedString::from(format!("print-track-{id:?}"));
                let state = window
                    .use_keyed_state(key.clone(), cx, |_, cx| (cx.focus_handle(), Rc::default()));
                let (focus, revealed) = state.read(cx).clone();
                div()
                    .relative()
                    .flex_none()
                    .track_focus(&focus)
                    .child(
                        Checkbox::new(key)
                            .small()
                            .text_size(BODY_SIZE)
                            .checked(dialog.chosen.contains(&id))
                            .disabled(busy || disabled)
                            .label(label)
                            .on_click(cx.listener(move |app, checked, _, cx| {
                                app.choose_print_track(id, *checked, cx);
                            })),
                    )
                    .child(reveal_focused(&focus, &revealed, &scroll))
            })
            .collect();
        div()
            .relative()
            .child(
                column()
                    .id("print-tracks")
                    .role(Role::Group)
                    .test_support()
                    .aria_label(pm::TRACKS.text(cx))
                    .gap_1()
                    .max_h(unit(TRACKS_HEIGHT))
                    .track_scroll(&scroll)
                    .overflow_y_scroll()
                    // Enter starts here too; Space changes the choice.
                    .on_action(cx.listener(|app, _: &StartPrint, window, cx| {
                        app.start_print(window, cx);
                    }))
                    .children(rows),
            )
            .vertical_scrollbar(&scroll)
    }

    pub(crate) fn print_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.document.print.dialog.as_ref()?;
        let p = palette(cx);
        let locale = Locale::get(cx);
        let request = dialog.request;
        let title = request.title().text(cx);
        let busy = dialog.busy();
        let tail = dialog.tail();
        let tails = request.has_tail().then(|| {
            let kinds = [
                (TailKind::Off, pm::TAIL_OFF),
                (TailKind::Auto, pm::TAIL_AUTO),
                (TailKind::Fixed, pm::TAIL_FIXED),
            ];
            let shown = kinds.iter().find(|(kind, _)| *kind == dialog.tail);
            let shown = shown.map_or("", |(_, label)| label.text(cx)).to_owned();
            let kinds = kinds
                .into_iter()
                .map(|(kind, label)| (label.text(cx).to_owned(), kind == dialog.tail, Some(kind)))
                .collect();
            let lengths = Tail::SECONDS
                .into_iter()
                .map(|seconds| {
                    let choice = match tail {
                        Tail::Fixed(_) => Tail::Fixed(seconds),
                        _ => Tail::Auto(seconds),
                    };
                    (
                        pm::tail_length(locale, choice),
                        seconds == dialog.tail_seconds,
                        Some(seconds),
                    )
                })
                .collect();
            [
                choice_row(
                    "print-tail",
                    pm::TAIL.text(cx),
                    shown,
                    kinds,
                    busy,
                    pick_tail,
                    cx,
                ),
                choice_row(
                    "print-tail-length",
                    pm::TAIL_LENGTH.text(cx),
                    pm::tail_length(locale, tail),
                    lengths,
                    busy || tail == Tail::Off,
                    pick_tail_length,
                    cx,
                ),
            ]
        });
        let edited = request == PrintRequest::Unfreeze
            && dialog
                .chosen
                .iter()
                .any(|&id| self.session.keeps_frozen_edits(id));
        let status = match &dialog.stage {
            Stage::Choosing => None,
            Stage::Capturing(_) => Some(pm::CAPTURING.text(cx).into()),
            Stage::Rendering(_, percent) => Some(pm::rendering(locale, *percent)),
            Stage::Canceling(_) => Some(pm::CANCELING.text(cx).to_owned()),
        };
        let line = |id: &'static str, role, text: SharedString| {
            div()
                .id(id)
                .role(role)
                .test_support()
                .aria_label(text.clone())
                .child(text)
        };
        let notice = dialog.notice.as_ref().map(|notice| notice.render(cx));
        let hint = |text: &'static str| div().text_color(p.secondary).child(text);
        let canceling = matches!(dialog.stage, Stage::Canceling(_));
        Some(
            import_backdrop(p)
                .id("print-dialog")
                .role(Role::Dialog)
                .test_support()
                .aria_label(title)
                .child(
                    import_card(p)
                        .key_context("FoilPrint")
                        .focus_trap("print-dialog", &self.document.trap)
                        .on_action(cx.listener(|app, _: &StartPrint, window, cx| {
                            if app.document.trap.is_focused(window) {
                                app.start_print(window, cx);
                            } else {
                                cx.propagate();
                            }
                        }))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .children(
                            (request != PrintRequest::Selection)
                                .then(|| self.print_track_choices(dialog, window, cx)),
                        )
                        .children(tails.into_iter().flatten())
                        .children(request.hint().map(|text| hint(text.text(cx))))
                        .children(edited.then(|| hint(pm::KEEPS_EDITS.text(cx))))
                        .children(
                            status.map(|text: String| {
                                line("print-status", Role::Status, text.into())
                            }),
                        )
                        .children(notice.map(|text| line("print-error", Role::Alert, text)))
                        .child(
                            row()
                                .gap_2()
                                .justify_end()
                                .child(
                                    button("print-cancel", m::CANCEL.text(cx))
                                        .tab_stop(true)
                                        .disabled(canceling)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.close_print(window, cx);
                                        })),
                                )
                                .child(
                                    button("print-start", request.start().text(cx))
                                        .tab_stop(true)
                                        .primary()
                                        .disabled(busy)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.start_print(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
