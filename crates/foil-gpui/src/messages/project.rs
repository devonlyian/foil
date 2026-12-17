use super::{Locale, Message, display_path, sentence};

use std::fmt::{self, Display};

use foil_audio::{ExportDepth, LeftoverExport};
use foil_project::session::storage::StorageError;

pub(crate) const MENU: Message = Message::new("Project", "프로젝트");
pub(crate) const NEW: Message = Message::new("New project", "새 프로젝트");
pub(crate) const OPEN: Message = Message::new("Open…", "열기…");
pub(crate) const SAVE: Message = Message::new("Save", "저장");
pub(crate) const SAVE_AS: Message = Message::new("Save as…", "다른 이름으로 저장…");
pub(crate) const UNTITLED: Message = Message::new("Untitled", "제목 없음");
pub(crate) const DONT_SAVE: Message = Message::new("Don’t save", "저장하지 않기");
pub(crate) const CANCEL: Message = Message::new("Cancel", "취소");
pub(crate) const SAVE_CHANGES_DETAIL: Message = Message::new(
    "Your changes will be lost if you don’t save them.",
    "저장하지 않으면 변경 사항이 사라집니다.",
);
pub(crate) const OPEN_PICKER: Message = Message::new("Open project", "프로젝트 열기");
pub(crate) const SAVING: Message = Message::new("Saving…", "저장 중…");
pub(crate) const OPENING: Message = Message::new("Opening…", "여는 중…");
pub(crate) const NOT_PROJECT: Message = Message::new(
    "Choose a .foil project file.",
    ".foil 프로젝트 파일을 선택하세요.",
);
pub(crate) const OPEN_CHANGED: Message = Message::new(
    "The project changed while another one was opening. Open the project again.",
    "여는 동안 현재 프로젝트가 변경되었습니다. 다시 열어 주세요.",
);
pub(crate) const SAVE_BLOCKED: Message = Message::new(
    "Finish or cancel the open dialog, then save.",
    "열려 있는 대화상자를 완료하거나 취소한 뒤 저장하세요.",
);
pub(crate) const PICKER_LOST: Message = Message::new(
    "The file dialog did not respond. Try again.",
    "파일 선택 창이 응답하지 않았습니다. 다시 시도하세요.",
);
pub(crate) const LOCATE: Message = Message::new("Locate…", "찾기…");
pub(crate) const LOCATE_MISSING: Message =
    Message::new("Locate missing media…", "누락된 미디어 찾기…");
pub(crate) const LOCATING: Message = Message::new("Locating media…", "미디어 찾는 중…");
pub(crate) const MISSING_TITLE: Message = Message::new("Missing media", "누락된 미디어");
pub(crate) const SEARCH_FOLDER: Message = Message::new("Search folder…", "폴더 검색…");
pub(crate) const SEARCH_PICKER: Message = Message::new("Search folder", "폴더 검색");
pub(crate) const NONE_FOUND: Message = Message::new(
    "No matching files in that folder.",
    "해당 폴더에 일치하는 파일이 없습니다.",
);
pub(crate) const RECOVER: Message = Message::new("Recover", "복구");
pub(crate) const DISCARD: Message = Message::new("Discard", "폐기");
pub(crate) const COLLECT: Message = Message::new("Collect media and save", "미디어 모으기 및 저장");
pub(crate) const COLLECT_NONE: Message = Message::new(
    "All media is already in the project folder.",
    "모든 미디어가 이미 프로젝트 폴더에 있습니다.",
);
pub(crate) const RECOVER_UNTITLED: Message = Message::new(
    "Recover the unsaved project?",
    "저장하지 않은 프로젝트를 복구할까요?",
);
pub(crate) const RECOVER_DETAIL: Message = Message::new(
    "Foil found changes from the last session that were not saved.",
    "복구 사본은 저장하지 않은 프로젝트로 열립니다.",
);
pub(crate) const EXPORT: Message = Message::new("Export WAV…", "WAV 내보내기…");
pub(crate) const EXPORT_CANCEL: Message = Message::new("Cancel export", "내보내기 취소");
pub(crate) const EXPORT_TITLE: Message = Message::new("Export WAV", "WAV 내보내기");
pub(crate) const EXPORT_RANGE: Message = Message::new("Range", "범위");
pub(crate) const EXPORT_WHOLE: Message = Message::new("Whole song", "곡 전체");
pub(crate) const EXPORT_NO_LOOP: Message =
    Message::new("Loop range (none set)", "루프 범위 (지정되지 않음)");
pub(crate) const EXPORT_DEPTH: Message = Message::new("Bit depth", "비트 깊이");
pub(crate) const EXPORT_START: Message = Message::new("Export…", "내보내기…");
pub(crate) const EXPORT_CANCELING: Message = Message::new("Canceling export…", "내보내기 취소 중…");
pub(crate) const EXPORTING: Message = Message::new("Exporting…", "내보내는 중…");
pub(crate) const EXPORT_CANCELED: Message = Message::new(
    "Export canceled. No file was written.",
    "내보내기를 취소했습니다. 파일을 쓰지 않았습니다.",
);
pub(crate) const EXPORT_BLOCKS: Message = Message::new(
    "Finish or cancel the export first.",
    "내보내기를 완료하거나 취소하세요.",
);

pub(crate) const fn depth(locale: Locale, depth: ExportDepth) -> &'static str {
    match depth {
        ExportDepth::Pcm16 => Message::new("16-bit", "16비트").in_locale(locale),
        ExportDepth::Pcm24 => Message::new("24-bit", "24비트").in_locale(locale),
        ExportDepth::Float32 => {
            Message::new("32-bit float", "32비트 부동 소수점").in_locale(locale)
        }
    }
}

pub(crate) fn export_file(project: &str) -> String {
    format!("{project}.wav")
}

pub(crate) fn export_length(locale: Locale, length: &str) -> String {
    sentence!(locale, "Length {length}", "길이 {length}")
}

pub(crate) fn exporting_file(locale: Locale, file: &str) -> String {
    sentence!(locale, "Exporting “{file}”…", "“{file}” 내보내는 중…")
}

pub(crate) fn export_percent(done: u64, total: u64) -> String {
    let percent = u128::from(done) * 100 / u128::from(total.max(1));
    format!("{percent}%")
}

pub(crate) fn exporting(locale: Locale, file: &str, done: u64, total: u64) -> String {
    format!(
        "{} {}",
        exporting_file(locale, file),
        export_percent(done, total)
    )
}

pub(crate) fn exported(locale: Locale, file: &str) -> String {
    sentence!(locale, "Exported “{file}”.", "“{file}”을 내보냈습니다.")
}

pub(crate) fn exported_clipped(locale: Locale, file: &str, peak_db: f32) -> String {
    sentence!(
        locale,
        "Exported “{file}”, but the mix peaked at +{peak_db:.1} dBFS and was clipped. Lower the Master gain and export again.",
        "“{file}”을 내보냈지만 믹스가 +{peak_db:.1} dBFS에 도달해 클리핑되었습니다. 마스터 게인을 낮추고 다시 내보내세요."
    )
}

/// Error sources disagree on a final period; strip it so each message adds exactly one.
fn clause(e: &impl Display) -> String {
    let mut text = e.to_string();
    if text.ends_with('.') {
        text.pop();
    }
    text
}

pub(crate) const EXPORT_EMPTY: Message = Message::new(
    "Add a clip before exporting.",
    "내보내려면 먼저 클립을 추가하세요.",
);

pub(crate) fn export_error(locale: Locale, e: &impl Display) -> String {
    sentence!(
        locale,
        "Could not export: {}.",
        "내보내지 못했습니다.\n{}",
        clause(e)
    )
}

pub(crate) fn export_file_error(locale: Locale, file: &str, e: &impl Display) -> String {
    sentence!(
        locale,
        "Could not export “{file}”: {}.",
        "“{file}”을 내보내지 못했습니다.\n{}",
        clause(e)
    )
}

pub(crate) fn export_exists(locale: Locale, file: &str) -> String {
    sentence!(
        locale,
        "“{file}” already exists. Choose it in the file dialog to replace it.",
        "“{file}”이 이미 있습니다. 파일 선택 창에서 해당 파일을 선택하면 교체할 수 있습니다."
    )
}

pub(crate) fn leftover_exports(locale: Locale, first: &LeftoverExport, count: usize) -> String {
    let path = display_path(&first.path);
    let reason = clause(&first.error);
    if count == 1 {
        sentence!(
            locale,
            "Could not remove the unfinished export “{path}”: {reason}. Delete it manually.",
            "완료되지 않은 내보내기 파일 “{path}”을 지우지 못했습니다. 직접 지우세요.\n{reason}"
        )
    } else {
        sentence!(
            locale,
            "Could not remove {count} unfinished exports, including “{path}”: {reason}. Delete them manually.",
            "“{path}”을 포함해 완료되지 않은 내보내기 파일 {count}개를 지우지 못했습니다. 직접 지우세요.\n{reason}"
        )
    }
}

pub(crate) fn export_cancel_error(locale: Locale, file: &str, e: &impl Display) -> String {
    sentence!(
        locale,
        "Export canceled, but the unfinished file for “{file}” could not be removed: {}.",
        "내보내기는 취소했지만 “{file}”의 미완성 파일을 지우지 못했습니다.\n{}",
        clause(e)
    )
}

pub(crate) fn collecting(locale: Locale, done: usize, total: usize) -> String {
    sentence!(
        locale,
        "Collecting media… {done} of {total}",
        "미디어 모으는 중… {total}개 중 {done}개"
    )
}

pub(crate) fn collect_error(locale: Locale, file: &str, e: &impl Display) -> String {
    sentence!(
        locale,
        "Could not collect {file}: {e}. Free up space or check the folder, then try again.",
        "{file}을 모으지 못했습니다. 공간을 확보하거나 폴더를 확인한 뒤 다시 시도하세요.\n{e}"
    )
}

pub(crate) fn recover_title(locale: Locale, name: &str) -> String {
    sentence!(
        locale,
        "Recover unsaved changes to “{name}”?",
        "“{name}”의 저장되지 않은 변경을 복구할까요?"
    )
}

pub(crate) fn recovery_damaged(locale: Locale, name: &str) -> String {
    sentence!(
        locale,
        "The recovery file for “{name}” could not be read and was ignored.",
        "“{name}”의 복구 파일을 읽을 수 없어 건너뛰었습니다."
    )
}

pub(crate) fn recovery_move_notice(
    locale: Locale,
    notice: String,
    error: Option<&std::io::Error>,
) -> String {
    match error {
        Some(error) => sentence!(
            locale,
            "{notice} Could not move the recovery file aside: {error}.",
            "{notice} 복구 파일을 옮기지 못했습니다.\n{error}"
        ),
        None => notice,
    }
}

pub(crate) fn with_notice(message: String, notice: Option<&str>) -> String {
    match notice {
        Some(notice) => format!("{message} {notice}"),
        None => message,
    }
}

pub(crate) fn autosave_error(locale: Locale, e: &impl Display) -> String {
    sentence!(
        locale,
        "Autosave failed: {e}. Save the project to keep your changes.",
        "자동 저장에 실패했습니다. 변경을 보관하려면 프로젝트를 저장하세요.\n{e}"
    )
}

pub(crate) fn discard_error(locale: Locale, e: &impl Display) -> String {
    sentence!(
        locale,
        "Could not discard the recovery file: {e}. Check the folder and try again.",
        "복구 파일을 폐기하지 못했습니다. 폴더를 확인한 뒤 다시 시도하세요.\n{e}"
    )
}

pub(crate) fn missing_label(locale: Locale, label: &str) -> String {
    sentence!(locale, "{label} · Missing", "{label} · 누락됨")
}

fn file_count(n: usize) -> impl Display {
    let unit = if n == 1 { "file" } else { "files" };
    fmt::from_fn(move |f| write!(f, "{n} {unit}"))
}

pub(crate) fn missing_detail(locale: Locale, n: usize) -> String {
    match locale {
        Locale::En if n == 1 => {
            "1 file can’t be found or no longer matches. Its clips stay silent until you locate it."
                .into()
        }
        Locale::En => format!(
            "{n} files can’t be found or no longer match. Their clips stay silent until you locate them."
        ),
        Locale::Ko => format!(
            "파일 {n}개를 찾을 수 없거나 내용이 바뀌었습니다. 올바른 파일을 지정할 때까지 해당 클립은 무음입니다."
        ),
    }
}

pub(crate) fn still_missing(locale: Locale, n: usize) -> String {
    match locale {
        Locale::En => format!(
            "{} still missing. Locate {} or search another folder.",
            file_count(n),
            if n == 1 { "it" } else { "them individually" }
        ),
        Locale::Ko => format!(
            "파일 {n}개를 아직 찾지 못했습니다. 개별 파일을 지정하거나 다른 폴더를 검색하세요."
        ),
    }
}

pub(crate) fn locate_picker(locale: Locale, file: &str) -> String {
    sentence!(locale, "Locate {file}", "{file} 찾기")
}

pub(crate) fn title(locale: Locale, name: &str, dirty: bool) -> String {
    if dirty {
        sentence!(locale, "{name} · Unsaved", "{name} · 저장되지 않음")
    } else {
        name.to_owned()
    }
}

pub(crate) fn save_changes_title(locale: Locale, name: &str) -> String {
    sentence!(
        locale,
        "Save changes to “{name}”?",
        "“{name}”의 변경을 저장할까요?"
    )
}

pub(crate) fn picker_error(locale: Locale, e: &impl Display) -> String {
    sentence!(
        locale,
        "Could not open the file dialog: {e:#}. Try again.",
        "파일 선택 창을 열지 못했습니다. 다시 시도하세요.\n{e:#}"
    )
}

pub(crate) fn save_error(locale: Locale, name: &str, e: &StorageError) -> String {
    if let StorageError::UpgradeBackupConflict(path) = e {
        let path = display_path(path);
        return sentence!(
            locale,
            "“{name}” was not changed because a different backup already exists. Use Save as to keep your changes in a new file.\n{path}",
            "다른 백업이 이미 있어 “{name}” 원본을 변경하지 않았습니다. 다른 이름으로 저장을 사용해 변경을 새 파일에 보관하세요.\n{path}"
        );
    }
    sentence!(
        locale,
        "Could not save “{name}”: {} Check the folder and try again.",
        "“{name}”을 저장하지 못했습니다. 폴더를 확인한 뒤 다시 시도하세요.\n{}",
        edit_error(e)
    )
}

pub(crate) fn open_error(locale: Locale, name: &str, e: &impl Display) -> String {
    sentence!(
        locale,
        "Could not open “{name}”: {} Check the file and try again.",
        "“{name}”을 열지 못했습니다. 파일을 확인한 뒤 다시 시도하세요.\n{}",
        edit_error(e)
    )
}

pub(crate) fn edit_error(e: &impl Display) -> impl Display + '_ {
    fmt::from_fn(move |f| write!(f, "{e}."))
}
