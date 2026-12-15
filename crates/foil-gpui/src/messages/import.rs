use std::path::Path;

use foil_project::time::TempoMap;

use super::transport::subgrid_time;

pub(crate) const IMPORT_WAV: &str = "Import WAV…";
pub(crate) const ADD_TO_TRACK: &str = "Add to selected track…";
pub(crate) const OPEN_DEMO: &str = "Open demo";
pub(crate) const UNTITLED: &str = "Untitled · In memory";
pub(crate) const UNSAVED: &str = "Unsaved · In memory";
pub(crate) const CLOSE_TITLE: &str = "Close without saving?";
pub(crate) const CLOSE_DETAIL: &str = "This project exists only in memory. Closing it discards your edits; the source files stay unchanged.";
pub(crate) const CLOSE: &str = "Close";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const PICKER: &str = "Choose WAV files to import";
pub(crate) const PICKER_LOST: &str =
    "The file picker did not respond. Open Import WAV to try again.";
pub(crate) const CHECKING: &str = "Checking WAV files…";
pub(crate) const DETAILS: &str = "Details…";
pub(crate) const DETAILS_TITLE: &str = "WAV import details";
pub(crate) const EDIT_CANCELLED: &str =
    "Import canceled because the project changed. Import the files again.";
pub(crate) const DROP_FILES: &str = "Drop WAV files here";
pub(crate) const ADD_TRACK: &str = "Add tracks at 1.1.1";
pub(crate) const PLACE_TITLE: &str = "Place WAV files";
pub(crate) const NEW_TRACK: &str = "New track";
pub(crate) const OCCUPIED: &str = "Occupied · Import to a new track";
pub(crate) const SEPARATE: &str = "Separate tracks";
pub(crate) const SEQUENCE: &str = "One track in sequence";
pub(crate) const IMPORT: &str = "Import";
pub(crate) const MEDIA_SEARCH: &str = "Search files and tracks";
pub(crate) const MEDIA_EMPTY: &str = "No WAV files in this project";
pub(crate) const MEDIA_NO_RESULTS: &str = "No matching files or tracks. Try another name.";
pub(crate) const BUILDING: &str = "Building waveform…";
pub(crate) const UNAVAILABLE: &str = "Media unavailable";
pub(crate) const WAVEFORM_FAILED: &str = "Waveform unavailable";
pub(crate) const RETRY: &str = "Retry";

pub(crate) fn window_error(error: &anyhow::Error) -> String {
    format!("Could not open the demo: {error:#}. Open demo to try again.")
}
pub(crate) fn picker_error(error: &anyhow::Error) -> String {
    format!("Could not open the file picker: {error:#}. Open Import WAV to try again.")
}
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
pub(crate) fn media_clip(file_and_track: &str, clip: &str, start: &str) -> String {
    format!("{file_and_track} · {clip} · Starts at {start}")
}
pub(crate) fn probe_error(path: &Path, error: &dyn std::fmt::Display) -> String {
    format!(
        "{}: {error}. Check access and select a readable mono or stereo PCM or float32 WAV.",
        file_name(path)
    )
}
pub(crate) fn project_position(beat: f64) -> String {
    let step = (beat * 4.).round() as u64;
    format!("{}.{}.{}", step / 16 + 1, step / 4 % 4 + 1, step % 4 + 1)
}
pub(crate) fn drop_preview(tempo: TempoMap, beat: f64, count: usize, target: &str) -> String {
    let files = if count == 1 { "file" } else { "files" };
    let mut text = format!("{count} {files} · {target} · {}", project_position(beat));
    if let Some(time) = subgrid_time(tempo, beat) {
        text.push_str(" · ");
        text.push_str(&time);
    }
    text
}
pub(crate) fn placement(target: &str, at: f64, added: usize, total: usize) -> String {
    format!(
        "{target} · {} · {added} new, {total} source tracks after import",
        project_position(at)
    )
}
pub(crate) fn placement_file(ix: usize, name: &str, start: f64, end: f64) -> String {
    format!("{}. {name} · {start:.3}–{end:.3} s", ix + 1)
}
pub(crate) fn position_error(error: &foil_project::time::TimeError) -> String {
    format!("Cannot import at this position: {error}. Choose an earlier position and try again.")
}
pub(crate) fn edit_error(error: &foil_project::session::EditError) -> String {
    format!("{error}.")
}
pub(crate) fn media_error(path: &Path, error: &dyn std::fmt::Display) -> String {
    format!(
        "{}: {error}. Restore the original file before retrying, or import the changed file as a new source.",
        file_name(path)
    )
}
pub(crate) fn waveform_error(path: &Path, error: &dyn std::fmt::Display) -> String {
    format!(
        "{}: {error}. Check the file before retrying.",
        file_name(path)
    )
}
pub(crate) fn cache_warning(error: &std::io::Error) -> String {
    format!("Waveform disk cache unavailable; using memory only: {error}")
}

#[cfg(test)]
mod tests {
    use foil_project::time::TempoMap;

    use super::drop_preview;

    #[test]
    fn unsnapped_drop_names_the_exact_time_without_changing_grid_labels() {
        let tempo = TempoMap::audio();
        assert_eq!(
            drop_preview(tempo, 1.25, 1, "New track"),
            "1 file · New track · 1.2.2"
        );
        assert_eq!(
            drop_preview(tempo, 1.26, 1, "New track"),
            "1 file · New track · 1.2.2 · 00:00.630"
        );
    }
}
