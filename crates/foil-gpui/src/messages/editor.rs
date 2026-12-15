pub(crate) const SELECT_CLIP: &str = "Select an audio or MIDI clip to edit.";
pub(crate) const WAVEFORM: &str = "Waveform";
pub(crate) const PIANO_ROLL: &str = "Piano roll";
pub(crate) const CLIP_GAIN: &str = "Clip gain";
pub(crate) const VELOCITY_SCALE: &str = "Velocity scale";
pub(crate) const VELOCITY: &str = "Velocity";
pub(crate) const VOLUME: &str = "Volume";
pub(crate) const LOWER_GAIN: &str = "Decrease clip gain";
pub(crate) const RAISE_GAIN: &str = "Increase clip gain";
pub(crate) const LOWER_VELOCITY: &str = "Decrease velocity scale";
pub(crate) const RAISE_VELOCITY: &str = "Increase velocity scale";

pub(crate) fn material_name(clip: &str, kind: &str) -> String {
    format!("{clip} · {kind}")
}

pub(crate) fn clip_gain(db: f32) -> String {
    if db < 0. {
        format!("−{:.1} dB", db.abs())
    } else {
        format!("{db:.1} dB")
    }
}

pub(crate) fn velocity_scale(percent: f32) -> String {
    format!("{percent:.0}%")
}
