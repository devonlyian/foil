use super::Message;

pub(crate) const SELECT_CLIP: Message = Message::new(
    "Select an audio or MIDI clip to edit.",
    "편집할 오디오 또는 MIDI 클립을 선택하세요.",
);
pub(crate) const WAVEFORM: Message = Message::new("Waveform", "파형");
pub(crate) const PIANO_ROLL: Message = Message::new("Piano roll", "피아노 롤");
pub(crate) const CLIP_GAIN: Message = Message::new("Clip gain", "클립 게인");
pub(crate) const VELOCITY_SCALE: Message = Message::new("Velocity scale", "벨로시티 배율");
pub(crate) const VELOCITY: Message = Message::new("Velocity", "벨로시티");
pub(crate) const VOLUME: Message = Message::new("Volume", "볼륨");
pub(crate) const LOWER_GAIN: Message = Message::new("Decrease clip gain", "클립 게인 낮추기");
pub(crate) const RAISE_GAIN: Message = Message::new("Increase clip gain", "클립 게인 높이기");
pub(crate) const LOWER_VELOCITY: Message =
    Message::new("Decrease velocity scale", "벨로시티 배율 낮추기");
pub(crate) const RAISE_VELOCITY: Message =
    Message::new("Increase velocity scale", "벨로시티 배율 높이기");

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
