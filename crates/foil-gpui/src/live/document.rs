//! The open Live Set and its file operations. All filesystem and analysis work runs in the
//! background; results apply only to the document they started from.

use super::*;
use crate::messages::{Locale, Message, display_path};
use foil_project::session::storage::live::{EXTENSION, LiveStorageError, Recovery};
use gpui_kit::component::ActiveTheme as _;
use std::{
    path::{Path, PathBuf},
    sync::{
        MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const RECOVERY_IDLE: Duration = Duration::from_secs(1);
/// A recovered draft has no saved counterpart, so no revision of it counts as saved.
const NEVER_SAVED: u64 = u64::MAX;

const BUSY: Message = Message::new(
    "Wait for the current file operation to finish.",
    "진행 중인 파일 작업이 끝날 때까지 기다리세요.",
);
const RUNNING: Message = Message::new(
    "Stop the track and turn the mic off first.",
    "먼저 반주를 정지하고 마이크를 끄세요.",
);
const SAVE: Message = Message::new("Save", "저장");
const DONT_SAVE: Message = Message::new("Don’t save", "저장하지 않기");
const CANCEL: Message = Message::new("Cancel", "취소");
const SAVE_CHANGES: Message = Message::new(
    "Save changes to this Live Set?",
    "이 라이브 세트의 변경 사항을 저장할까요?",
);
const SAVE_CHANGES_DETAIL: Message = Message::new(
    "Your changes will be lost if you don’t save them.",
    "저장하지 않으면 변경 사항이 사라집니다.",
);
const RECOVERY_TITLE: Message = Message::new(
    "Recover unsaved Live Set changes?",
    "저장하지 않은 라이브 세트 변경 사항을 복구할까요?",
);
const RECOVERY_SAME: Message = Message::new(
    "Foil found changes that were not saved.",
    "저장하지 않은 변경 사항이 있습니다.",
);
const RECOVERY_DIFFERENT: Message = Message::new(
    "The file changed after these unsaved changes were made. The recovered copy can only be saved with Save As.",
    "이 변경 사항을 만든 뒤 파일이 바뀌었습니다. 복구본은 다른 이름으로만 저장할 수 있습니다.",
);
const RECOVER: Message = Message::new("Recover", "복구");
const DISCARD_RECOVERY: Message = Message::new("Discard and open saved", "폐기하고 저장본 열기");
const RECOVERY_UNREADABLE: Message = Message::new(
    "The recovery copy could not be read. The saved set is open.",
    "복구 사본을 읽을 수 없어 저장본을 열었습니다.",
);
const RECOVERY_FAILED: Message = Message::new(
    "The recovery copy could not be written. Save the Live Set.",
    "복구 사본을 쓰지 못했습니다. 라이브 세트를 저장하세요.",
);
const CLEANUP_FAILED: Message = Message::new(
    "Saved, but the old recovery copy could not be removed. Check the set folder.",
    "저장했지만 이전 복구 사본을 지우지 못했습니다. 세트 폴더를 확인하세요.",
);
const DISCARD_FAILED: Message = Message::new(
    "The old recovery copy could not be removed. It may be offered again.",
    "이전 복구 사본을 지우지 못해 다시 복구 안내가 표시될 수 있습니다.",
);
const SAVE_AS_CANCELED: Message = Message::new(
    "Save As canceled. The current set is still open.",
    "다른 이름으로 저장을 취소했습니다. 현재 세트는 그대로 열려 있습니다.",
);
const DEFAULT_NAME: &str = "Live Set";
const UNTITLED_SONG: &str = "Untitled";
const OPEN_PICKER: Message = Message::new("Open Live Set", "라이브 세트 열기");
const ADD_PICKER: Message = Message::new("Add backing tracks", "반주 추가");
const RELINK_PICKER: Message = Message::new("Locate backing file", "반주 파일 찾기");
const NOT_LIVE_SET: Message =
    Message::new("Choose a .foil-live file.", ".foil-live 파일을 선택하세요.");
const PICKER_FAILED: Message = Message::new(
    "The file dialog did not respond. Try again.",
    "파일 선택 창이 응답하지 않았습니다. 다시 시도하세요.",
);
const READ_ONLY: Message = Message::new(
    "This Live Set is read-only. Use Save As first.",
    "읽기 전용 라이브 세트입니다. 먼저 다른 이름으로 저장하세요.",
);
const FULL: Message = Message::new(
    "A Live Set holds up to 256 songs.",
    "라이브 세트에는 최대 256곡을 담을 수 있습니다.",
);
const CREATING: Message = Message::new("Creating…", "만드는 중…");
const OPENING: Message = Message::new("Opening…", "여는 중…");
const SAVING: Message = Message::new("Saving…", "저장 중…");
const ADDING: Message = Message::new("Adding backing tracks…", "반주 추가 중…");
const RELINKING: Message = Message::new("Checking the file…", "파일 확인 중…");
const CANCELING: Message = Message::new("Canceling…", "취소 중…");
const ADD_CANCELED: Message = Message::new(
    "Canceled. No songs were added.",
    "취소했습니다. 추가한 곡이 없습니다.",
);
const RELINKED: Message = Message::new("Backing file restored.", "반주 파일을 복구했습니다.");
const DIFFERENT_FILE: Message = Message::new(
    "That is a different file. Choose the original backing file.",
    "다른 파일입니다. 원래 반주 파일을 선택하세요.",
);
const DAMAGED_COPY: Message = Message::new(
    "A changed copy is in the set’s media folder. Move it elsewhere, then try again:",
    "세트의 media 폴더에 변경된 사본이 있습니다. 다른 곳으로 옮긴 뒤 다시 시도하세요:",
);
const NOT_ADDED: Message = Message::new("Files not added", "추가하지 못한 파일");
const DISMISS: Message = Message::new("Dismiss", "닫기");
const INVALID: Message = Message::new(
    "Invalid or unsupported file.",
    "손상되었거나 지원하지 않는 파일입니다.",
);
const CONFLICT: Message = Message::new(
    "The file changed or the destination is occupied. Reopen it or use Save As.",
    "파일이 바뀌었거나 대상이 이미 사용 중입니다. 다시 열거나 다른 이름으로 저장하세요.",
);
const UNCONFIRMED: Message = Message::new(
    "Saving could not be confirmed. Reopen the set or use Save As.",
    "저장 완료를 확인하지 못했습니다. 다시 열거나 다른 이름으로 저장하세요.",
);

pub(crate) struct LiveDocument {
    pub(crate) set: LiveSet,
    /// Locked on file workers only.
    pub(crate) file: Arc<Mutex<LiveFile>>,
    pub(crate) saved_revision: u64,
    pub(crate) path: PathBuf,
}

impl LiveDocument {
    fn new(file: LiveFile, set: LiveSet, saved_revision: u64) -> Self {
        Self {
            path: file.path().to_owned(),
            file: Arc::new(Mutex::new(file)),
            set,
            saved_revision,
        }
    }

    pub(crate) fn dirty(&self) -> bool {
        self.set.revision() != self.saved_revision
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LiveFileAction {
    New,
    Open,
    Save,
    SaveAs,
    Close,
    Add,
    Relink(SongId),
    Quit,
}

/// What continues once unsaved changes are saved or discarded.
#[derive(Clone, Copy)]
enum Next {
    New,
    Open,
    Close,
    Quit,
}

#[derive(Clone, Copy)]
enum Step {
    /// A picker or prompt is waiting on the user, so there is no progress to show.
    Choosing,
    Creating,
    Opening,
    Saving,
    SavingAs,
    Adding {
        done: usize,
        total: usize,
    },
    Relinking,
}

enum Failure {
    Storage(LiveStorageError),
    Audio(LiveAudioError),
    Model(LiveError),
}

impl From<LiveStorageError> for Failure {
    fn from(error: LiveStorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<LiveAudioError> for Failure {
    fn from(error: LiveAudioError) -> Self {
        Self::Audio(error)
    }
}

impl From<LiveError> for Failure {
    fn from(error: LiveError) -> Self {
        Self::Model(error)
    }
}

impl Failure {
    fn text(&self, locale: Locale) -> String {
        match self {
            Self::Storage(error) => storage_text(error, locale),
            Self::Audio(error) => error.to_string(),
            Self::Model(error) => error.to_string(),
        }
    }
}

fn storage_text(error: &LiveStorageError, locale: Locale) -> String {
    match error {
        LiveStorageError::Invalid => INVALID.in_locale(locale).into(),
        LiveStorageError::ReadOnly => READ_ONLY.in_locale(locale).into(),
        LiveStorageError::Conflict => CONFLICT.in_locale(locale).into(),
        LiveStorageError::RecoveryCleanup(error) => {
            format!("{}\n{error}", CLEANUP_FAILED.in_locale(locale))
        }
        LiveStorageError::Unconfirmed(error) => {
            format!("{}\n{error}", UNCONFIRMED.in_locale(locale))
        }
        error => error.to_string(),
    }
}

#[derive(Default)]
pub(crate) struct FileTasks {
    step: Option<Step>,
    task: Option<Task<()>>,
    canceled: Arc<AtomicBool>,
    recovery: Option<Task<()>>,
    failures: Vec<(String, Failure)>,
}

impl FileTasks {
    pub(crate) fn busy(&self) -> bool {
        self.step.is_some()
    }

    pub(crate) fn cancellable(&self) -> bool {
        matches!(
            self.step,
            Some(Step::Adding { .. } | Step::Relinking | Step::SavingAs)
        ) && !self.canceled.load(Ordering::Relaxed)
    }

    pub(crate) fn status(&self, cx: &App) -> Option<SharedString> {
        let step = self.step?;
        if self.canceled.load(Ordering::Relaxed) {
            return Some(CANCELING.text(cx).into());
        }
        Some(match step {
            Step::Choosing => return None,
            Step::Creating => CREATING.text(cx).into(),
            Step::Opening => OPENING.text(cx).into(),
            Step::Saving | Step::SavingAs => SAVING.text(cx).into(),
            Step::Adding { done, total } => {
                format!("{} {}/{total}", ADDING.text(cx), done + 1).into()
            }
            Step::Relinking => RELINKING.text(cx).into(),
        })
    }

    fn start(&mut self, step: Step) {
        self.step = Some(step);
        self.canceled = Arc::default();
    }
}

impl Drop for FileTasks {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Relaxed);
    }
}

fn lock(file: &Mutex<LiveFile>) -> MutexGuard<'_, LiveFile> {
    file.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The file name without its extension, cut to what a set or song name may hold.
fn name_from(path: &Path, fallback: &str) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name: String = stem.trim().chars().take(MAX_NAME_CHARS).collect();
    if name.is_empty() {
        fallback.into()
    } else {
        name
    }
}

fn default_folder() -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Copies one chosen file into the bundle and measures it, unless the set already has it.
fn import(
    file: &Mutex<LiveFile>,
    path: &Path,
    known: &[Arc<LiveMedia>],
    canceled: &AtomicBool,
) -> Result<LiveSong, Failure> {
    let cancel = || canceled.load(Ordering::Relaxed);
    let staged = lock(file).stage_media(path, &cancel)?;
    let digest = staged.digest();
    let media = match known.iter().find(|media| media.digest() == digest) {
        Some(media) => {
            staged.publish_unless(media.kind(), &cancel)?;
            LiveMedia::clone(media)
        }
        None => {
            let info = analyze(staged.reader()?, &cancel)?;
            staged.publish_unless(info.kind, &cancel)?;
            LiveMedia::new(digest, info.kind, info.rate_hz, info.frames, info.analysis)?
        }
    };
    Ok(LiveSong::new(&name_from(path, UNTITLED_SONG), media)?)
}

enum Relink {
    Restored,
    DifferentFile,
    DamagedCopy(PathBuf),
}

fn relink(
    file: &Mutex<LiveFile>,
    path: &Path,
    digest: MediaDigest,
    kind: MediaKind,
    canceled: &AtomicBool,
) -> Result<Relink, LiveStorageError> {
    let staged = lock(file).stage_media(path, &|| canceled.load(Ordering::Relaxed))?;
    if staged.digest() != digest {
        return Ok(Relink::DifferentFile);
    }
    match staged.publish_unless(kind, &|| canceled.load(Ordering::Relaxed)) {
        Ok(()) => Ok(Relink::Restored),
        Err(LiveStorageError::Conflict) => {
            let copy = format!("media/{digest}.{}", kind.extension());
            Ok(Relink::DamagedCopy(lock(file).path().with_file_name(copy)))
        }
        Err(error) => Err(error),
    }
}

impl FoilApp {
    pub(crate) fn live_file(
        &mut self,
        action: LiveFileAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live.pending.is_some() && !matches!(action, LiveFileAction::Quit)
            || self.live.applying_edit()
        {
            self.live_notice(crate::messages::live::WAIT_TO_EDIT.text(cx), cx);
            return;
        }
        if self.live.files.busy()
            || self.live.rack.busy() && !matches!(action, LiveFileAction::Quit)
        {
            self.live_notice(BUSY.text(cx), cx);
            return;
        }
        if !matches!(action, LiveFileAction::Add | LiveFileAction::Relink(_))
            && self.live_plugin_decision_pending(window, cx)
        {
            return;
        }
        match action {
            LiveFileAction::New => self.leave_live_document(Next::New, window, cx),
            LiveFileAction::Open => self.leave_live_document(Next::Open, window, cx),
            LiveFileAction::Close => self.leave_live_document(Next::Close, window, cx),
            LiveFileAction::Quit => self.leave_live_document(Next::Quit, window, cx),
            LiveFileAction::Save => self.save_live(false, None, window, cx),
            LiveFileAction::SaveAs => self.save_live(true, None, window, cx),
            LiveFileAction::Add => self.add_live_backing(window, cx),
            LiveFileAction::Relink(song) => self.relink_live_backing(song, window, cx),
        }
    }

    pub(crate) fn cancel_live_file_task(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.live.files.cancellable() {
            self.live.files.canceled.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    /// Writes the recovery copy once the document has been left alone for a moment.
    pub(crate) fn schedule_live_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live.files.recovery = None;
        let wanted = |document: &LiveDocument| document.dirty() && !document.set.is_read_only();
        if !self.live.document.as_ref().is_some_and(wanted) {
            return;
        }
        self.live.files.recovery = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(RECOVERY_IDLE).await;
            let Ok(Some((set, file))) = view.update(cx, |app, _| {
                let document = app
                    .live
                    .document
                    .as_ref()
                    .filter(|document| wanted(document))?;
                Some((document.set.clone(), Arc::clone(&document.file)))
            }) else {
                return;
            };
            let written = cx
                .background_spawn(async move { lock(&file).save_recovery(&set) })
                .await;
            if let Err(error) = written {
                view.update(cx, |app, cx| {
                    let locale = Locale::get(cx);
                    let text = format!(
                        "{}\n{}",
                        RECOVERY_FAILED.in_locale(locale),
                        storage_text(&error, locale)
                    );
                    app.live_notice(text, cx);
                })
                .ok(); // The window closed.
            }
        }));
    }

    pub(crate) fn render_live_file_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.live.files.failures.is_empty() {
            return None;
        }
        let locale = Locale::get(cx);
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(NOT_ADDED.text(cx))
                        .child(live_button(
                            "live-file-dismiss",
                            DISMISS.text(cx),
                            false,
                            true,
                            |app, window, cx| {
                                app.dismiss_live_file_panel(window, cx);
                            },
                            cx,
                        )),
                )
                .child(
                    div()
                        .id("live-file-failures")
                        .max_h_24()
                        .overflow_y_scroll()
                        .children(
                            self.live
                                .files
                                .failures
                                .iter()
                                .map(|(name, failure)| format!("{name}: {}", failure.text(locale))),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn dismiss_live_file_panel(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let shown = !self.live.files.failures.is_empty();
        if shown {
            self.live.files.failures.clear();
            cx.notify();
        }
        shown
    }

    fn live_storage_notice(&mut self, error: &LiveStorageError, cx: &mut Context<Self>) {
        let text = storage_text(error, Locale::get(cx));
        self.live_notice(text, cx);
    }

    /// Whether the open document is still the one an operation started from.
    fn is_live_file(&self, file: &Arc<Mutex<LiveFile>>) -> bool {
        self.live
            .document
            .as_ref()
            .is_some_and(|document| Arc::ptr_eq(&document.file, file))
    }

    fn finish_live_task(&mut self, cx: &mut Context<Self>) {
        self.live.files.step = None;
        cx.notify();
    }

    fn install_live_document(
        &mut self,
        document: Option<LiveDocument>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.live.files.recovery = None;
        self.live.files.failures.clear();
        self.live_reset(window, cx);
        self.live.document = document;
        self.live_changed(window, cx);
    }

    fn leave_live_document(&mut self, next: Next, window: &mut Window, cx: &mut Context<Self>) {
        // Quitting releases audio with the window; the others replace the set under it.
        if !matches!(next, Next::Quit) && self.live_running() {
            self.live_notice(RUNNING.text(cx), cx);
            return;
        }
        if !self.live.document.as_ref().is_some_and(LiveDocument::dirty) {
            self.proceed_live(next, false, window, cx);
            return;
        }
        let response = window.prompt(
            PromptLevel::Warning,
            SAVE_CHANGES.text(cx),
            Some(SAVE_CHANGES_DETAIL.text(cx)),
            &[
                PromptButton::new(SAVE.text(cx)),
                PromptButton::new(DONT_SAVE.text(cx)),
                PromptButton::cancel(CANCEL.text(cx)),
            ],
            cx,
        );
        self.live.files.start(Step::Choosing);
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = response.await;
            view.update_in(cx, |app, window, cx| {
                app.finish_live_task(cx);
                match answer {
                    Ok(0) => app.save_live(false, Some(next), window, cx),
                    Ok(1) => app.proceed_live(next, true, window, cx),
                    _ => {}
                }
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }

    /// `discard` drops the unsaved changes of the open set, but only once it is really replaced.
    fn proceed_live(
        &mut self,
        next: Next,
        discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match next {
            Next::New => self.new_live_set(discard, window, cx),
            Next::Open => self.open_live_set(discard, window, cx),
            Next::Close | Next::Quit if discard => self.discard_live_set(next, window, cx),
            Next::Close => self.install_live_document(None, window, cx),
            Next::Quit => self.finish_live_quit(window, cx),
        }
    }

    fn discard_live_set(&mut self, next: Next, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = &self.live.document else {
            return;
        };
        let file = Arc::clone(&document.file);
        self.live.files.recovery = None;
        self.live.files.start(Step::Saving);
        let discard = cx.background_spawn(async move {
            let file = lock(&file);
            if file.is_read_only() {
                Ok(())
            } else {
                file.discard_recovery()
            }
        });
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let discarded = discard.await;
            view.update_in(cx, |app, window, cx| {
                app.finish_live_task(cx);
                match discarded {
                    Ok(()) => {
                        app.install_live_document(None, window, cx);
                        if matches!(next, Next::Quit) {
                            app.finish_live_quit(window, cx);
                        }
                    }
                    Err(error) => app.live_storage_notice(&error, cx),
                }
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }

    fn discard_replaced_recovery(&self, cx: &mut Context<Self>) {
        let Some(document) = &self.live.document else {
            return;
        };
        let file = Arc::clone(&document.file);
        let path = document.path.clone();
        let generation = self.live.generation + 1;
        let cleanup = cx.background_spawn(async move {
            let file = lock(&file);
            if file.is_read_only() {
                Ok(())
            } else {
                file.discard_recovery()
            }
        });
        cx.spawn(async move |view, cx| {
            if let Err(error) = cleanup.await {
                view.update(cx, |app, cx| {
                    if app.live.generation == generation {
                        app.live_notice(
                            format!(
                                "{} {}: {error}",
                                DISCARD_FAILED.text(cx),
                                display_path(&path)
                            ),
                            cx,
                        );
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    fn new_live_set(&mut self, discard: bool, window: &mut Window, cx: &mut Context<Self>) {
        let selection = cx.prompt_for_new_path(&default_folder(), Some(DEFAULT_NAME));
        self.live.files.start(Step::Choosing);
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let path = match selection.await {
                Ok(Ok(path)) => Ok(path),
                _ => Err(()),
            };
            let Ok(Some(path)) = path else {
                view.update(cx, |app, cx| {
                    app.finish_live_task(cx);
                    if path.is_err() {
                        app.live_notice(PICKER_FAILED.text(cx), cx);
                    }
                })
                .ok(); // The window closed.
                return;
            };
            if view
                .update(cx, |app, cx| {
                    app.live.files.step = Some(Step::Creating);
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let created = cx
                .background_spawn(async move {
                    let set = LiveSet::new(&name_from(&path, DEFAULT_NAME))?;
                    let file = LiveFile::create(&path, &set)?;
                    Ok::<_, LiveStorageError>((file, set))
                })
                .await;
            view.update_in(cx, |app, window, cx| {
                app.finish_live_task(cx);
                match created {
                    Ok((file, set)) => {
                        if discard {
                            app.discard_replaced_recovery(cx);
                        }
                        let revision = set.revision();
                        let document = LiveDocument::new(file, set, revision);
                        app.install_live_document(Some(document), window, cx);
                    }
                    Err(error) => app.live_storage_notice(&error, cx),
                }
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }

    fn open_live_set(&mut self, discard: bool, window: &mut Window, cx: &mut Context<Self>) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(OPEN_PICKER.text(cx).into()),
        });
        self.live.files.start(Step::Choosing);
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let path = match selection.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                _ => Err(()),
            };
            let Ok(Some(path)) = path else {
                view.update(cx, |app, cx| {
                    app.finish_live_task(cx);
                    if path.is_err() {
                        app.live_notice(PICKER_FAILED.text(cx), cx);
                    }
                })
                .ok(); // The window closed.
                return;
            };
            if !path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case(EXTENSION))
            {
                view.update(cx, |app, cx| {
                    app.finish_live_task(cx);
                    app.live_notice(NOT_LIVE_SET.text(cx), cx);
                })
                .ok();
                return;
            }
            let Ok(current) = view.update(cx, |app, cx| {
                app.live.files.step = Some(Step::Opening);
                cx.notify();
                app.live
                    .document
                    .as_ref()
                    .map(|document| (document.path.clone(), Arc::clone(&document.file)))
            }) else {
                return;
            };
            let opened = cx
                .background_spawn(async move {
                    // The open set holds its own writer lock, so the candidate shares it. The open
                    // document stays as it is until the candidate replaces it.
                    let previous = current.and_then(|(open_path, file)| {
                        std::fs::canonicalize(&path)
                            .is_ok_and(|chosen| chosen == open_path)
                            .then_some(file)
                    });
                    let mut discard = discard;
                    let (file, set) = match previous {
                        Some(previous) => {
                            let (file, set) = lock(&previous).reopen()?;
                            if std::mem::take(&mut discard) && !file.is_read_only() {
                                file.discard_recovery()?;
                            }
                            (file, set)
                        }
                        None => LiveFile::open(&path)?,
                    };
                    let recovery = file.recovery();
                    Ok::<_, LiveStorageError>((file, set, recovery, discard))
                })
                .await;
            // `discard` still applies to the set being replaced.
            let (file, set, recovery, discard) = match opened {
                Ok(opened) => opened,
                Err(error) => {
                    view.update(cx, |app, cx| {
                        app.finish_live_task(cx);
                        app.live_storage_notice(&error, cx);
                    })
                    .ok(); // The window closed.
                    return;
                }
            };
            view.update_in(cx, |app, window, cx| {
                let unreadable = recovery.is_err();
                match recovery {
                    Ok(Some(recovery)) => {
                        app.offer_live_recovery(file, set, recovery, discard, window, cx);
                    }
                    _ => {
                        app.finish_live_task(cx);
                        if discard {
                            app.discard_replaced_recovery(cx);
                        }
                        let revision = set.revision();
                        let document = LiveDocument::new(file, set, revision);
                        app.install_live_document(Some(document), window, cx);
                        if unreadable {
                            app.live_notice(RECOVERY_UNREADABLE.text(cx), cx);
                        }
                    }
                }
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }

    fn offer_live_recovery(
        &mut self,
        file: LiveFile,
        set: LiveSet,
        recovery: Recovery,
        discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = if recovery.matches_base {
            RECOVERY_SAME
        } else {
            RECOVERY_DIFFERENT
        };
        let response = window.prompt(
            PromptLevel::Warning,
            RECOVERY_TITLE.text(cx),
            Some(detail.text(cx)),
            &[
                PromptButton::new(RECOVER.text(cx)),
                PromptButton::new(DISCARD_RECOVERY.text(cx)),
                PromptButton::cancel(CANCEL.text(cx)),
            ],
            cx,
        );
        self.live.files.step = Some(Step::Choosing);
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = response.await;
            let (file, cleanup) = if matches!(answer, Ok(1)) && !file.is_read_only() {
                cx.background_spawn(async move {
                    let cleanup = file.discard_recovery();
                    (file, cleanup)
                })
                .await
            } else {
                (file, Ok(()))
            };
            view.update_in(cx, |app, window, cx| {
                app.finish_live_task(cx);
                if let Err(error) = cleanup {
                    app.live_notice(format!("{} {error}", DISCARD_FAILED.text(cx)), cx);
                    return;
                }
                let document = match answer {
                    Ok(0) => LiveDocument::new(file, recovery.draft, NEVER_SAVED),
                    Ok(1) => {
                        let revision = set.revision();
                        LiveDocument::new(file, set, revision)
                    }
                    _ => return,
                };
                if discard {
                    app.discard_replaced_recovery(cx);
                }
                app.install_live_document(Some(document), window, cx);
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }

    fn save_live(
        &mut self,
        as_new: bool,
        next: Option<Next>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = &self.live.document else {
            return;
        };
        if as_new || document.set.is_read_only() {
            self.save_live_as(next, window, cx);
            return;
        }
        let set = document.set.clone();
        let file = Arc::clone(&document.file);
        let revision = set.revision();
        self.live.files.recovery = None;
        self.live.files.start(Step::Saving);
        let worker = Arc::clone(&file);
        let save = cx.background_spawn(async move { lock(&worker).save(&set) });
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let saved = save.await;
            view.update_in(cx, |app, window, cx| {
                app.finish_live_task(cx);
                if !app.is_live_file(&file) {
                    return;
                }
                match saved {
                    Ok(()) | Err(LiveStorageError::RecoveryCleanup(_)) => {
                        if let Some(document) = &mut app.live.document {
                            document.saved_revision = revision;
                        }
                        if let Err(warning) = saved {
                            app.live_storage_notice(&warning, cx);
                            app.live_changed(window, cx);
                        } else {
                            app.after_live_save(next, window, cx);
                        }
                    }
                    Err(error) => {
                        app.live_storage_notice(&error, cx);
                        app.schedule_live_recovery(window, cx);
                    }
                }
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }

    fn after_live_save(&mut self, next: Option<Next>, window: &mut Window, cx: &mut Context<Self>) {
        self.live_changed(window, cx);
        // Changes made while saving ask again.
        if let Some(next) = next {
            self.leave_live_document(next, window, cx);
        }
    }

    fn save_live_as(&mut self, next: Option<Next>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = &self.live.document else {
            return;
        };
        let file = Arc::clone(&document.file);
        let folder = document
            .path
            .parent()
            .and_then(Path::parent)
            .map_or_else(default_folder, Path::to_owned);
        let name = name_from(&document.path, DEFAULT_NAME);
        let selection = cx.prompt_for_new_path(&folder, Some(&name));
        self.live.files.start(Step::Choosing);
        let canceled = Arc::clone(&self.live.files.canceled);
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let path = match selection.await {
                Ok(Ok(path)) => Ok(path),
                _ => Err(()),
            };
            let Ok(Some(path)) = path else {
                view.update(cx, |app, cx| {
                    app.finish_live_task(cx);
                    if path.is_err() {
                        app.live_notice(PICKER_FAILED.text(cx), cx);
                    }
                })
                .ok(); // The window closed.
                return;
            };
            // Read the set now, so edits made while the dialog was open are included.
            let Ok(Some(set)) = view.update(cx, |app, cx| {
                app.live.files.step = Some(Step::SavingAs);
                app.live.files.recovery = None;
                cx.notify();
                app.live
                    .document
                    .as_ref()
                    .filter(|document| Arc::ptr_eq(&document.file, &file))
                    .map(|document| document.set.clone())
            }) else {
                view.update(cx, |app, cx| app.finish_live_task(cx)).ok();
                return;
            };
            let revision = set.revision();
            let source = Arc::clone(&file);
            let saved = cx
                .background_spawn(async move {
                    let source = lock(&source);
                    let target =
                        source.save_as(&path, &set, &|| canceled.load(Ordering::Relaxed))?;
                    let writable = if set.is_read_only() {
                        Some(target.writable_copy(&set)?)
                    } else {
                        None
                    };
                    let cleanup = if source.is_read_only() {
                        Ok(())
                    } else {
                        source.discard_recovery()
                    };
                    Ok::<_, LiveStorageError>((target, writable, cleanup))
                })
                .await;
            view.update_in(cx, |app, window, cx| {
                app.finish_live_task(cx);
                if !app.is_live_file(&file) {
                    return;
                }
                match saved {
                    Ok((target, writable, cleanup)) => {
                        if let Some(document) = &mut app.live.document {
                            document.path = target.path().to_owned();
                            document.file = Arc::new(Mutex::new(target));
                            document.saved_revision = revision;
                            if let Some(set) = writable {
                                document.set = set;
                            }
                        }
                        if let Err(error) = cleanup {
                            app.live_notice(format!("{} {error}", CLEANUP_FAILED.text(cx)), cx);
                            app.live_changed(window, cx);
                        } else {
                            app.after_live_save(next, window, cx);
                        }
                    }
                    Err(LiveStorageError::Cancelled) => {
                        app.live_notice(SAVE_AS_CANCELED.text(cx), cx);
                        app.schedule_live_recovery(window, cx);
                    }
                    Err(error) => {
                        app.live_storage_notice(&error, cx);
                        app.schedule_live_recovery(window, cx);
                    }
                }
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }

    fn add_live_backing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = &self.live.document else {
            return;
        };
        let refusal = if document.set.is_read_only() {
            Some(READ_ONLY)
        } else if document.set.songs().len() >= MAX_SONGS {
            Some(FULL)
        } else if self.live_running() {
            Some(RUNNING)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            self.live_notice(refusal.text(cx), cx);
            return;
        }
        let file = Arc::clone(&document.file);
        let room = MAX_SONGS - document.set.songs().len();
        let mut known: Vec<_> = document.set.media().cloned().collect();
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(ADD_PICKER.text(cx).into()),
        });
        self.live.files.failures.clear();
        self.live.files.start(Step::Choosing);
        let canceled = Arc::clone(&self.live.files.canceled);
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let paths = match selection.await {
                Ok(Ok(paths)) => Ok(paths.unwrap_or_default()),
                _ => Err(()),
            };
            let Ok(mut paths) = paths else {
                view.update(cx, |app, cx| {
                    app.finish_live_task(cx);
                    app.live_notice(PICKER_FAILED.text(cx), cx);
                })
                .ok(); // The window closed.
                return;
            };
            let over_limit = paths.len() > room;
            paths.truncate(room);
            let total = paths.len();
            let mut songs = Vec::with_capacity(total);
            let mut failures = Vec::new();
            // One at a time, in the order the picker returned them.
            for (done, path) in paths.into_iter().enumerate() {
                if canceled.load(Ordering::Relaxed) {
                    break;
                }
                if view
                    .update(cx, |app, cx| {
                        app.live.files.step = Some(Step::Adding { done, total });
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let (file, media, canceled) =
                    (Arc::clone(&file), known.clone(), Arc::clone(&canceled));
                let imported = cx
                    .background_spawn(async move { import(&file, &path, &media, &canceled) })
                    .await;
                match imported {
                    Ok(song) => {
                        known.push(Arc::clone(song.media()));
                        songs.push(song);
                    }
                    Err(failure) => failures.push((name, failure)),
                }
            }
            view.update_in(cx, |app, window, cx| {
                app.finish_live_task(cx);
                if !app.is_live_file(&file) {
                    return;
                }
                if canceled.load(Ordering::Relaxed) {
                    app.live_notice(ADD_CANCELED.text(cx), cx);
                    return;
                }
                app.live.files.failures = failures;
                if !songs.is_empty() {
                    app.live_change(LiveChange::Add(songs), window, cx);
                }
                if over_limit {
                    app.live_notice(FULL.text(cx), cx);
                }
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }

    fn relink_live_backing(&mut self, song: SongId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = &self.live.document else {
            return;
        };
        let Some(media) = document.set.song(song).map(LiveSong::media) else {
            return;
        };
        let (digest, kind) = (media.digest(), media.kind());
        let file = Arc::clone(&document.file);
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(RELINK_PICKER.text(cx).into()),
        });
        self.live.files.start(Step::Choosing);
        let canceled = Arc::clone(&self.live.files.canceled);
        self.live.files.task = Some(cx.spawn_in(window, async move |view, cx| {
            let path = match selection.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                _ => Err(()),
            };
            let Ok(Some(path)) = path else {
                view.update(cx, |app, cx| {
                    app.finish_live_task(cx);
                    if path.is_err() {
                        app.live_notice(PICKER_FAILED.text(cx), cx);
                    }
                })
                .ok(); // The window closed.
                return;
            };
            if view
                .update(cx, |app, cx| {
                    app.live.files.step = Some(Step::Relinking);
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let worker = Arc::clone(&file);
            let cancel = Arc::clone(&canceled);
            let restored = cx
                .background_spawn(async move { relink(&worker, &path, digest, kind, &cancel) })
                .await;
            view.update_in(cx, |app, window, cx| {
                app.finish_live_task(cx);
                if !app.is_live_file(&file) {
                    return;
                }
                match restored {
                    Ok(Relink::Restored) => {
                        app.live_media_relinked(digest, window, cx);
                        app.live_notice(RELINKED.text(cx), cx);
                    }
                    Ok(Relink::DifferentFile) => app.live_notice(DIFFERENT_FILE.text(cx), cx),
                    Ok(Relink::DamagedCopy(copy)) => {
                        let text = format!("{}\n{}", DAMAGED_COPY.text(cx), display_path(&copy));
                        app.live_notice(text, cx);
                    }
                    Err(LiveStorageError::Cancelled) => {}
                    Err(error) => app.live_storage_notice(&error, cx),
                }
            })
            .ok(); // The window closed.
        }));
        cx.notify();
    }
}
