use std::fmt::{self, Display};

use foil_audio::{ExportDepth, LeftoverExport};

pub(crate) const MENU: &str = "Project";
pub(crate) const NEW: &str = "New project";
pub(crate) const OPEN: &str = "Open…";
pub(crate) const SAVE: &str = "Save";
pub(crate) const SAVE_AS: &str = "Save as…";
pub(crate) const UNTITLED: &str = "Untitled";
pub(crate) const DONT_SAVE: &str = "Don’t save";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const SAVE_CHANGES_DETAIL: &str = "Your changes will be lost if you don’t save them.";
pub(crate) const OPEN_PICKER: &str = "Open project";
pub(crate) const SAVING: &str = "Saving…";
pub(crate) const OPENING: &str = "Opening…";
pub(crate) const NOT_PROJECT: &str = "Choose a .foil project file.";
pub(crate) const OPEN_CHANGED: &str =
    "The project changed while another one was opening. Open the project again.";
pub(crate) const SAVE_BLOCKED: &str = "Finish or cancel the open dialog, then save.";
pub(crate) const PICKER_LOST: &str = "The file dialog did not respond. Try again.";
pub(crate) const LOCATE: &str = "Locate…";
pub(crate) const LOCATE_MISSING: &str = "Locate missing media…";
pub(crate) const LOCATING: &str = "Locating media…";
pub(crate) const MISSING_TITLE: &str = "Missing media";
pub(crate) const SEARCH_FOLDER: &str = "Search folder…";
pub(crate) const SEARCH_PICKER: &str = "Search folder";
pub(crate) const NONE_FOUND: &str = "No matching files in that folder.";
pub(crate) const RECOVER: &str = "Recover";
pub(crate) const DISCARD: &str = "Discard";
pub(crate) const COLLECT: &str = "Collect media and save";
pub(crate) const COLLECT_NONE: &str = "All media is already in the project folder.";
pub(crate) const RECOVER_UNTITLED: &str = "Recover the unsaved project?";
pub(crate) const RECOVER_DETAIL: &str =
    "Foil found changes from the last session that were not saved.";
pub(crate) const EXPORT: &str = "Export WAV…";
pub(crate) const EXPORT_CANCEL: &str = "Cancel export";
pub(crate) const EXPORT_TITLE: &str = "Export WAV";
pub(crate) const EXPORT_RANGE: &str = "Range";
pub(crate) const EXPORT_WHOLE: &str = "Whole song";
pub(crate) const EXPORT_NO_LOOP: &str = "Loop range (none set)";
pub(crate) const EXPORT_DEPTH: &str = "Bit depth";
pub(crate) const EXPORT_START: &str = "Export…";
pub(crate) const EXPORT_CANCELING: &str = "Canceling export…";
pub(crate) const EXPORTING: &str = "Exporting…";
pub(crate) const EXPORT_CANCELED: &str = "Export canceled. No file was written.";
pub(crate) const EXPORT_BLOCKS: &str = "Finish or cancel the export first.";

pub(crate) const fn depth(depth: ExportDepth) -> &'static str {
    match depth {
        ExportDepth::Pcm16 => "16-bit",
        ExportDepth::Pcm24 => "24-bit",
        ExportDepth::Float32 => "32-bit float",
    }
}

pub(crate) fn export_file(project: &str) -> String {
    format!("{project}.wav")
}

pub(crate) fn export_length(length: &str) -> String {
    format!("Length {length}")
}

pub(crate) fn exporting_file(file: &str) -> String {
    format!("Exporting “{file}”…")
}

pub(crate) fn export_percent(done: u64, total: u64) -> String {
    let percent = u128::from(done) * 100 / u128::from(total.max(1));
    format!("{percent}%")
}

pub(crate) fn exporting(file: &str, done: u64, total: u64) -> String {
    format!("{} {}", exporting_file(file), export_percent(done, total))
}

pub(crate) fn exported(file: &str) -> String {
    format!("Exported “{file}”.")
}

pub(crate) fn exported_clipped(file: &str, peak_db: f32) -> String {
    format!(
        "Exported “{file}”, but the mix peaked at +{peak_db:.1} dBFS and was clipped. Lower the Master gain and export again."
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

pub(crate) fn export_error(e: &impl Display) -> String {
    format!("Could not export: {}.", clause(e))
}

pub(crate) fn export_file_error(file: &str, e: &impl Display) -> String {
    format!("Could not export “{file}”: {}.", clause(e))
}

pub(crate) fn export_exists(file: &str) -> String {
    format!("“{file}” already exists. Choose it in the file dialog to replace it.")
}

pub(crate) fn leftover_exports(first: &LeftoverExport, count: usize) -> String {
    let path = first.path.display();
    let reason = clause(&first.error);
    if count == 1 {
        format!("Could not remove the unfinished export “{path}”: {reason}. Delete it manually.")
    } else {
        format!(
            "Could not remove {count} unfinished exports, including “{path}”: {reason}. Delete them manually."
        )
    }
}

pub(crate) fn export_cancel_error(file: &str, e: &impl Display) -> String {
    format!(
        "Export canceled, but the unfinished file for “{file}” could not be removed: {}.",
        clause(e)
    )
}

pub(crate) fn collecting(done: usize, total: usize) -> String {
    format!("Collecting media… {done} of {total}")
}

pub(crate) fn collect_error(file: &str, e: &impl Display) -> String {
    format!("Could not collect {file}: {e}. Free up space or check the folder, then try again.")
}

pub(crate) fn recover_title(name: &str) -> String {
    format!("Recover unsaved changes to “{name}”?")
}

pub(crate) fn recovery_damaged(name: &str) -> String {
    format!("The recovery file for “{name}” could not be read and was ignored.")
}

pub(crate) fn recovery_move_notice(notice: String, error: Option<&std::io::Error>) -> String {
    match error {
        Some(error) => format!("{notice} Could not move the recovery file aside: {error}."),
        None => notice,
    }
}

pub(crate) fn with_notice(message: String, notice: Option<&str>) -> String {
    match notice {
        Some(notice) => format!("{message} {notice}"),
        None => message,
    }
}

pub(crate) fn autosave_error(e: &impl Display) -> String {
    format!("Autosave failed: {e}. Save the project to keep your changes.")
}

pub(crate) fn discard_error(e: &impl Display) -> String {
    format!("Could not discard the recovery file: {e}. Check the folder and try again.")
}

pub(crate) fn missing_label(label: &str) -> String {
    format!("{label} · Missing")
}

fn file_count(n: usize) -> impl Display {
    let unit = if n == 1 { "file" } else { "files" };
    fmt::from_fn(move |f| write!(f, "{n} {unit}"))
}

pub(crate) fn missing_detail(n: usize) -> String {
    format!(
        "{} can’t be found or no longer match. Their clips stay silent until you locate them.",
        file_count(n)
    )
}

pub(crate) fn still_missing(n: usize) -> String {
    format!(
        "{} still missing. Locate them individually or search another folder.",
        file_count(n)
    )
}

pub(crate) fn locate_picker(file: &str) -> String {
    format!("Locate {file}")
}

pub(crate) fn title(name: &str, dirty: bool) -> String {
    if dirty {
        format!("{name} · Unsaved")
    } else {
        name.to_owned()
    }
}

pub(crate) fn save_changes_title(name: &str) -> String {
    format!("Save changes to “{name}”?")
}

pub(crate) fn picker_error(e: &anyhow::Error) -> String {
    format!("Could not open the file dialog: {e:#}. Try again.")
}

pub(crate) fn save_error(name: &str, e: &impl Display) -> String {
    format!(
        "Could not save “{name}”: {} Check the folder and try again.",
        edit_error(e)
    )
}

pub(crate) fn open_error(name: &str, e: &impl Display) -> String {
    format!(
        "Could not open “{name}”: {} Check the file and try again.",
        edit_error(e)
    )
}

pub(crate) fn edit_error(e: &impl Display) -> impl Display + '_ {
    fmt::from_fn(move |f| write!(f, "{e}."))
}
