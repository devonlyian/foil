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
pub(crate) const RECORD: &str = "Record";
pub(crate) const RECORD_UNAVAILABLE: &str = "Recording requires an audio engine";
pub(crate) const CLICK: &str = "Click";
pub(crate) const CLICK_UNAVAILABLE: &str = "The metronome requires an audio engine";
pub(crate) const METER: &str = "4/4";
pub(crate) const KEY: &str = "B♭ maj";

pub(crate) fn bar_position(bar: usize, beat: usize, subdivision: usize) -> String {
    format!("{bar:03}.{beat:02}.{subdivision:02}")
}

pub(crate) fn elapsed_time(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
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
