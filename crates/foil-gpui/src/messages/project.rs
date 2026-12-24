use super::{Locale, catalog, display_path, sentence};

use std::fmt::{self, Display};

use foil_audio::{ExportDepth, LeftoverExport};
use foil_project::session::storage::StorageError;

catalog! { "project":
    pub(crate) const MENU = "Project", "프로젝트";
    pub(crate) const NEW = "New project", "새 프로젝트";
    pub(crate) const OPEN = "Open…", "열기…";
    pub(crate) const SAVE = "Save", "저장";
    pub(crate) const SAVE_AS = "Save as…", "다른 이름으로 저장…";
    pub(crate) const UNTITLED = "Untitled", "제목 없음";
    pub(crate) const DONT_SAVE = "Don’t save", "저장하지 않기";
    pub(crate) const CANCEL = "Cancel", "취소";
    pub(crate) const SAVE_CHANGES_DETAIL =
        "Your changes will be lost if you don’t save them.",
        "저장하지 않으면 변경 사항이 사라집니다.";
    pub(crate) const OPEN_PICKER = "Open project", "프로젝트 열기";
    pub(crate) const SAVING = "Saving…", "저장 중…";
    pub(crate) const OPENING = "Opening…", "여는 중…";
    pub(crate) const NOT_PROJECT = "Choose a .foil project file.", ".foil 프로젝트 파일을 선택하세요.";
    pub(crate) const OPEN_CHANGED =
        "The project changed while another one was opening. Open the project again.",
        "여는 동안 현재 프로젝트가 변경되었습니다. 다시 열어 주세요.";
    pub(crate) const SAVE_BLOCKED =
        "Finish or cancel the open dialog, then save.",
        "열려 있는 대화상자를 완료하거나 취소한 뒤 저장하세요.";
    pub(crate) const PICKER_LOST =
        "The file dialog did not respond. Try again.",
        "파일 선택 창이 응답하지 않았습니다. 다시 시도하세요.";
    pub(crate) const LOCATE = "Locate…", "찾기…";
    pub(crate) const LOCATE_MISSING = "Locate missing media…", "누락된 미디어 찾기…";
    pub(crate) const LOCATING = "Locating media…", "미디어 찾는 중…";
    pub(crate) const MISSING_TITLE = "Missing media", "누락된 미디어";
    pub(crate) const SEARCH_FOLDER = "Search folder…", "폴더 검색…";
    pub(crate) const SEARCH_PICKER = "Search folder", "폴더 검색";
    pub(crate) const NONE_FOUND = "No matching files in that folder.", "해당 폴더에 일치하는 파일이 없습니다.";
    pub(crate) const RECOVER = "Recover", "복구";
    pub(crate) const DISCARD = "Discard", "폐기";
    pub(crate) const COLLECT = "Collect media and save", "미디어 모으기 및 저장";
    pub(crate) const COLLECT_NONE =
        "All media is already in the project folder.",
        "모든 미디어가 이미 프로젝트 폴더에 있습니다.";
    pub(crate) const RECOVER_UNTITLED = "Recover the unsaved project?", "저장하지 않은 프로젝트를 복구할까요?";
    pub(crate) const RECOVER_DETAIL =
        "Foil found changes from the last session that were not saved.",
        "복구 사본은 저장하지 않은 프로젝트로 열립니다.";
    pub(crate) const EXPORT = "Export WAV…", "WAV 내보내기…";
    pub(crate) const EXPORT_STEMS = "Export stems…", "스템 내보내기…";
    pub(crate) const EXPORT_CANCEL = "Cancel export", "내보내기 취소";
    pub(crate) const EXPORT_TITLE = "Export WAV", "WAV 내보내기";
    pub(crate) const STEMS_TITLE = "Export stems", "스템 내보내기";
    pub(crate) const STEMS_CHANNELS = "Channels", "채널";
    pub(crate) const STEMS_SELECT = "Select", "선택";
    pub(crate) const STEMS_ALL = "All", "모두";
    pub(crate) const STEMS_ACTIVE = "Active", "활성";
    pub(crate) const STEMS_NONE = "None", "없음";
    pub(crate) const EXPORT_RANGE = "Range", "범위";
    pub(crate) const EXPORT_WHOLE = "Whole song", "곡 전체";
    pub(crate) const EXPORT_NO_LOOP = "Loop range (none set)", "루프 범위 (지정되지 않음)";
    pub(crate) const EXPORT_TAIL = "Auto tail", "자동 테일";
    pub(crate) const EXPORT_DEPTH = "Bit depth", "비트 깊이";
    pub(crate) const EXPORT_START = "Export…", "내보내기…";
    pub(crate) const EXPORT_CANCELING = "Canceling export…", "내보내기 취소 중…";
    pub(crate) const EXPORTING = "Exporting…", "내보내는 중…";
    pub(crate) const EXPORT_CANCELED =
        "Export canceled. No file was written.",
        "내보내기를 취소했습니다. 파일을 쓰지 않았습니다.";
    pub(crate) const EXPORT_BLOCKS = "Finish or cancel the export first.", "내보내기를 완료하거나 취소하세요.";
    pub(crate) const EXPORT_EMPTY = "Add a clip before exporting.", "내보내려면 먼저 클립을 추가하세요.";
    pub(crate) const EXPORT_NO_STEMS = "Choose at least one channel.", "채널을 하나 이상 선택하세요.";
    pub(crate) const EXPORT_SILENCED_STEMS =
        "Solo silences the chosen channels. Choose one that is heard.",
        "선택한 채널은 솔로 때문에 들리지 않습니다. 들리는 채널을 선택하세요.";
    pub(crate) const EXPORT_FOLDER = "Export here", "여기에 내보내기";
    const STEM_MUTED = "{name} (Muted)", "{name} (뮤트)";
    const DEPTH_PCM16 = "16-bit", "16비트";
    const DEPTH_PCM24 = "24-bit", "24비트";
    const DEPTH_FLOAT32 = "32-bit float", "32비트 부동 소수점";
    const TAIL_OFF = "Off", "끔";
    const TAIL_LIMIT = "Up to {seconds} s", "최대 {seconds}초";
    const EXPORT_LENGTH = "Length {length}", "길이 {length}";
    const EXPORTING_FILE = "Exporting “{file}”…", "“{file}” 내보내는 중…";
    const EXPORTED = "Exported “{file}”.", "“{file}”을 내보냈습니다.";
    const EXPORTED_CLIPPED =
        "Exported “{file}”, but the mix peaked at +{peak} dBFS and was clipped. Lower the Master gain and export again.",
        "“{file}”을 내보냈지만 믹스가 +{peak} dBFS에 도달해 클리핑되었습니다. 마스터 게인을 낮추고 다시 내보내세요.";
    const EXPORTED_STEMS_ONE =
        "Exported {count} stem to “{folder}”.",
        "“{folder}” 폴더에 스템 {count}개를 내보냈습니다.";
    const EXPORTED_STEMS_MANY =
        "Exported {count} stems to “{folder}”.",
        "“{folder}” 폴더에 스템 {count}개를 내보냈습니다.";
    const EXPORTED_STEMS_CLIPPED =
        "Exported stems to “{folder}”, but {clipped} of {count} clipped. The highest peak was +{peak} dBFS. Choose 32-bit float to keep the peaks.",
        "“{folder}” 폴더에 스템을 내보냈지만 {count}개 중 {clipped}개가 클리핑되었습니다. 최고 피크는 +{peak} dBFS입니다. 32비트 부동 소수점을 선택하면 피크가 보존됩니다.";
    const EXPORT_FAILED = "Could not export: {reason}.", "내보내지 못했습니다.\n{reason}";
    const EXPORT_FILE_FAILED =
        "Could not export “{file}”: {reason}.",
        "“{file}”을 내보내지 못했습니다.\n{reason}";
    const EXPORT_EXISTS =
        "“{file}” already exists. Choose it in the file dialog to replace it.",
        "“{file}”이 이미 있습니다. 파일 선택 창에서 해당 파일을 선택하면 교체할 수 있습니다.";
    const LEFTOVER_EXPORT_ONE =
        "Could not remove the unfinished export “{path}”: {reason}. Delete it manually.",
        "완료되지 않은 내보내기 파일 “{path}”을 지우지 못했습니다. 직접 지우세요.\n{reason}";
    const LEFTOVER_EXPORT_MANY =
        "Could not remove {count} unfinished exports, including “{path}”: {reason}. Delete them manually.",
        "“{path}”을 포함해 완료되지 않은 내보내기 파일 {count}개를 지우지 못했습니다. 직접 지우세요.\n{reason}";
    const EXPORT_CANCEL_FAILED =
        "Export canceled, but the unfinished file for “{file}” could not be removed: {reason}.",
        "내보내기는 취소했지만 “{file}”의 미완성 파일을 지우지 못했습니다.\n{reason}";
    const COLLECTING =
        "Collecting media… {done} of {total}",
        "미디어 모으는 중… {total}개 중 {done}개";
    const COLLECT_FAILED =
        "Could not collect {file}: {error}. Free up space or check the folder, then try again.",
        "{file}을 모으지 못했습니다. 공간을 확보하거나 폴더를 확인한 뒤 다시 시도하세요.\n{error}";
    const RECOVER_NAMED =
        "Recover unsaved changes to “{name}”?",
        "“{name}”의 저장되지 않은 변경을 복구할까요?";
    const RECOVERY_DAMAGED =
        "The recovery file for “{name}” could not be read and was ignored.",
        "“{name}”의 복구 파일을 읽을 수 없어 건너뛰었습니다.";
    const RECOVERY_MOVE_FAILED =
        "{notice} Could not move the recovery file aside: {error}.",
        "{notice} 복구 파일을 옮기지 못했습니다.\n{error}";
    const AUTOSAVE_FAILED =
        "Autosave failed: {error}. Save the project to keep your changes.",
        "자동 저장에 실패했습니다. 변경을 보관하려면 프로젝트를 저장하세요.\n{error}";
    const DISCARD_FAILED =
        "Could not discard the recovery file: {error}. Check the folder and try again.",
        "복구 파일을 폐기하지 못했습니다. 폴더를 확인한 뒤 다시 시도하세요.\n{error}";
    const MISSING_LABEL = "{label} · Missing", "{label} · 누락됨";
    const MISSING_DETAIL_ONE =
        "{count} file can’t be found or no longer matches. Its clips stay silent until you locate it.",
        "파일 {count}개를 찾을 수 없거나 내용이 바뀌었습니다. 올바른 파일을 지정할 때까지 해당 클립은 무음입니다.";
    const MISSING_DETAIL_MANY =
        "{count} files can’t be found or no longer match. Their clips stay silent until you locate them.",
        "파일 {count}개를 찾을 수 없거나 내용이 바뀌었습니다. 올바른 파일을 지정할 때까지 해당 클립은 무음입니다.";
    const STILL_MISSING_ONE =
        "{count} file still missing. Locate it or search another folder.",
        "파일 {count}개를 아직 찾지 못했습니다. 개별 파일을 지정하거나 다른 폴더를 검색하세요.";
    const STILL_MISSING_MANY =
        "{count} files still missing. Locate them individually or search another folder.",
        "파일 {count}개를 아직 찾지 못했습니다. 개별 파일을 지정하거나 다른 폴더를 검색하세요.";
    const LOCATE_FILE = "Locate {file}", "{file} 찾기";
    const UNSAVED_TITLE = "{name} · Unsaved", "{name} · 저장되지 않음";
    const SAVE_CHANGES_TITLE = "Save changes to “{name}”?", "“{name}”의 변경을 저장할까요?";
    const DIALOG_FAILED =
        "Could not open the file dialog: {error}. Try again.",
        "파일 선택 창을 열지 못했습니다. 다시 시도하세요.\n{error}";
    const BACKUP_CONFLICT =
        "“{name}” was not changed because a different backup already exists. Use Save as to keep your changes in a new file.\n{path}",
        "다른 백업이 이미 있어 “{name}” 원본을 변경하지 않았습니다. 다른 이름으로 저장을 사용해 변경을 새 파일에 보관하세요.\n{path}";
    const SAVE_FAILED =
        "Could not save “{name}”: {reason} Check the folder and try again.",
        "“{name}”을 저장하지 못했습니다. 폴더를 확인한 뒤 다시 시도하세요.\n{reason}";
    const OPEN_FAILED =
        "Could not open “{name}”: {reason} Check the file and try again.",
        "“{name}”을 열지 못했습니다. 파일을 확인한 뒤 다시 시도하세요.\n{reason}";
}

pub(crate) fn depth(locale: Locale, depth: ExportDepth) -> &'static str {
    match depth {
        ExportDepth::Pcm16 => DEPTH_PCM16,
        ExportDepth::Pcm24 => DEPTH_PCM24,
        ExportDepth::Float32 => DEPTH_FLOAT32,
    }
    .in_locale(locale)
}

/// A choice of Auto tail. Zero seconds is off.
pub(crate) fn tail(locale: Locale, seconds: u32) -> String {
    if seconds == 0 {
        TAIL_OFF.in_locale(locale).to_owned()
    } else {
        sentence!(locale, TAIL_LIMIT, seconds)
    }
}

pub(crate) fn export_file(project: &str) -> String {
    format!("{project}.wav")
}

pub(crate) fn export_length(locale: Locale, length: &str) -> String {
    sentence!(locale, EXPORT_LENGTH, length)
}

pub(crate) fn exporting_file(locale: Locale, file: &str) -> String {
    sentence!(locale, EXPORTING_FILE, file)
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
    sentence!(locale, EXPORTED, file)
}

pub(crate) fn exported_clipped(locale: Locale, file: &str, peak_db: f32) -> String {
    sentence!(
        locale,
        EXPORTED_CLIPPED,
        file,
        peak = format_args!("{peak_db:.1}")
    )
}

pub(crate) fn stem_muted(locale: Locale, name: &str) -> String {
    sentence!(locale, STEM_MUTED, name)
}

pub(crate) fn exported_stems(locale: Locale, folder: &str, count: usize) -> String {
    if count == 1 {
        sentence!(locale, EXPORTED_STEMS_ONE, count, folder)
    } else {
        sentence!(locale, EXPORTED_STEMS_MANY, count, folder)
    }
}

pub(crate) fn exported_stems_clipped(
    locale: Locale,
    folder: &str,
    clipped: usize,
    count: usize,
    peak_db: f32,
) -> String {
    sentence!(
        locale,
        EXPORTED_STEMS_CLIPPED,
        folder,
        clipped,
        count,
        peak = format_args!("{peak_db:.1}")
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

pub(crate) fn export_error(locale: Locale, e: &impl Display) -> String {
    sentence!(locale, EXPORT_FAILED, reason = clause(e))
}

pub(crate) fn export_file_error(locale: Locale, file: &str, e: &impl Display) -> String {
    sentence!(locale, EXPORT_FILE_FAILED, file, reason = clause(e))
}

pub(crate) fn export_exists(locale: Locale, file: &str) -> String {
    sentence!(locale, EXPORT_EXISTS, file)
}

pub(crate) fn leftover_exports(locale: Locale, first: &LeftoverExport, count: usize) -> String {
    let path = display_path(&first.path);
    let reason = clause(&first.error);
    if count == 1 {
        sentence!(locale, LEFTOVER_EXPORT_ONE, path, reason)
    } else {
        sentence!(locale, LEFTOVER_EXPORT_MANY, count, path, reason)
    }
}

pub(crate) fn export_cancel_error(locale: Locale, file: &str, e: &impl Display) -> String {
    sentence!(locale, EXPORT_CANCEL_FAILED, file, reason = clause(e))
}

pub(crate) fn collecting(locale: Locale, done: usize, total: usize) -> String {
    sentence!(locale, COLLECTING, done, total)
}

pub(crate) fn collect_error(locale: Locale, file: &str, e: &impl Display) -> String {
    sentence!(locale, COLLECT_FAILED, file, error = e)
}

pub(crate) fn recover_title(locale: Locale, name: &str) -> String {
    sentence!(locale, RECOVER_NAMED, name)
}

pub(crate) fn recovery_damaged(locale: Locale, name: &str) -> String {
    sentence!(locale, RECOVERY_DAMAGED, name)
}

pub(crate) fn recovery_move_notice(
    locale: Locale,
    notice: String,
    error: Option<&std::io::Error>,
) -> String {
    match error {
        Some(error) => sentence!(locale, RECOVERY_MOVE_FAILED, notice, error),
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
    sentence!(locale, AUTOSAVE_FAILED, error = e)
}

pub(crate) fn discard_error(locale: Locale, e: &impl Display) -> String {
    sentence!(locale, DISCARD_FAILED, error = e)
}

pub(crate) fn missing_label(locale: Locale, label: &str) -> String {
    sentence!(locale, MISSING_LABEL, label)
}

pub(crate) fn missing_detail(locale: Locale, count: usize) -> String {
    if count == 1 {
        sentence!(locale, MISSING_DETAIL_ONE, count)
    } else {
        sentence!(locale, MISSING_DETAIL_MANY, count)
    }
}

pub(crate) fn still_missing(locale: Locale, count: usize) -> String {
    if count == 1 {
        sentence!(locale, STILL_MISSING_ONE, count)
    } else {
        sentence!(locale, STILL_MISSING_MANY, count)
    }
}

pub(crate) fn locate_picker(locale: Locale, file: &str) -> String {
    sentence!(locale, LOCATE_FILE, file)
}

pub(crate) fn title(locale: Locale, name: &str, dirty: bool) -> String {
    if dirty {
        sentence!(locale, UNSAVED_TITLE, name)
    } else {
        name.to_owned()
    }
}

pub(crate) fn save_changes_title(locale: Locale, name: &str) -> String {
    sentence!(locale, SAVE_CHANGES_TITLE, name)
}

pub(crate) fn picker_error(locale: Locale, e: &impl Display) -> String {
    sentence!(locale, DIALOG_FAILED, error = format_args!("{e:#}"))
}

pub(crate) fn save_error(locale: Locale, name: &str, e: &StorageError) -> String {
    if let StorageError::UpgradeBackupConflict(path) = e {
        let path = display_path(path);
        return sentence!(locale, BACKUP_CONFLICT, name, path);
    }
    sentence!(locale, SAVE_FAILED, name, reason = edit_error(e))
}

pub(crate) fn open_error(locale: Locale, name: &str, e: &impl Display) -> String {
    sentence!(locale, OPEN_FAILED, name, reason = edit_error(e))
}

pub(crate) fn edit_error(e: &impl Display) -> impl Display + '_ {
    fmt::from_fn(move |f| write!(f, "{e}."))
}
