use std::fmt::{self, Display};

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
