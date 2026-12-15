use std::time::Duration;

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

pub(crate) fn loop_bounds(start: f64, end: f64) -> String {
    let position = |beat: f64| {
        let steps = (beat * 4.).round() as usize;
        bar_position(steps / 16 + 1, steps / 4 % 4 + 1, steps % 4 + 1)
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
