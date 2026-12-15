use std::time::Duration;

use foil_project::time::{TICKS_PER_SECOND, TempoMap};

pub(crate) const PLAY: &str = "Play";
pub(crate) const PAUSE: &str = "Pause";
pub(crate) const PLAY_AT_END: &str = "Return to song start or seek before playing";
pub(crate) const STOP: &str = "Stop";
pub(crate) const RETURN: &str = "Return";
pub(crate) const RETURN_TO_START: &str = "Return to song start";
pub(crate) const LOOP: &str = "Loop";
pub(crate) const LOOP_ON: &str = "Loop on";
pub(crate) const LOOP_OFF: &str = "Loop off";
pub(crate) const LOOP_RANGE: &str = "Loop bars 5–8";
pub(crate) const LOOP_WHOLE: &str = "Loop whole song";
pub(crate) const SET_LOOP_START: &str = "Set loop start";
pub(crate) const SET_LOOP_END: &str = "Set loop end";
pub(crate) const LOOP_MINIMUM: &str = "Choose at least one beat, or loop the whole song.";
pub(crate) const LOOP_MARKER: &str = "Loop range";
pub(crate) const LOOP_DRAG: &str =
    "Drag to set a range. Use the View menu to set a boundary at the cursor.";
pub(crate) const EMPTY_PLAY: &str = "Import a WAV file to play.";
pub(crate) const AUDIO_UNAVAILABLE: &str = "Audio output unavailable";
pub(crate) const RECORD: &str = "Record";
pub(crate) const RECORD_UNAVAILABLE: &str = "Recording requires an audio engine";
pub(crate) const CLICK: &str = "Click";
pub(crate) const CLICK_UNAVAILABLE: &str = "The metronome requires an audio engine";
pub(crate) const RECORD_UNIMPLEMENTED: &str = "Recording is not implemented yet";
pub(crate) const CLICK_UNIMPLEMENTED: &str = "The metronome is not implemented yet";
pub(crate) const METER: &str = "4/4";
pub(crate) const KEY: &str = "B♭ maj";

pub(crate) fn bar_position(bar: usize, beat: usize, subdivision: usize) -> String {
    format!("{bar:03}.{beat:02}.{subdivision:02}")
}

pub(crate) fn subgrid_time(tempo: TempoMap, beat: f64) -> Option<String> {
    let time = tempo.time_at(beat).ok()?;
    let snapped = tempo.time_at((beat * 4.).round() / 4.);
    (snapped != Ok(time)).then(|| {
        elapsed_time(Duration::from_millis(
            time.ticks() / (TICKS_PER_SECOND / 1000),
        ))
    })
}

pub(crate) fn loop_bounds(tempo: TempoMap, start: f64, end: f64) -> String {
    let position = |beat: f64| {
        let steps = (beat * 4.).round() as usize;
        let base = bar_position(steps / 16 + 1, steps / 4 % 4 + 1, steps % 4 + 1);
        if let Some(time) = subgrid_time(tempo, beat) {
            format!("{base} ({time})")
        } else {
            base
        }
    };
    format!("Loop {} – {}", position(start), position(end))
}

pub(crate) fn elapsed_time(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds >= 3600 {
        return format!(
            "{:02}:{:02}:{:02}.{:03}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            elapsed.subsec_millis()
        );
    }
    format!(
        "{:02}:{:02}.{:03}",
        seconds / 60,
        seconds % 60,
        elapsed.subsec_millis(),
    )
}

pub(crate) fn tempo(bpm: f64) -> String {
    format!("{bpm:.2} BPM")
}

#[cfg(test)]
mod tests {
    use foil_project::time::TempoMap;

    use super::loop_bounds;

    #[test]
    fn unsnapped_loop_names_each_free_boundary_without_changing_grid_labels() {
        let tempo = TempoMap::audio();
        assert_eq!(loop_bounds(tempo, 1., 3.), "Loop 001.02.01 – 001.04.01");
        assert_eq!(
            loop_bounds(tempo, 1.125, 3.),
            "Loop 001.02.02 (00:00.562) – 001.04.01"
        );
    }
}
