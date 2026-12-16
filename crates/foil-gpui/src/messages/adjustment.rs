use super::{Locale, Message, sentence};

pub(crate) const CONFIRM: Message = Message::new("Set value", "값 설정");
pub(crate) const CANCEL: Message = Message::new("Cancel", "취소");
pub(crate) const GAIN: Message = Message::new("Gain", "게인");
pub(crate) const CLIP_GAIN: Message = Message::new("Clip gain", "클립 게인");
pub(crate) const PAN: Message = Message::new("Pan", "팬");
pub(crate) const VELOCITY: Message = Message::new("Velocity scale", "벨로시티 배율");

pub(crate) fn parameter(target: &str, name: &str) -> String {
    format!("{target} · {name}")
}

pub(crate) fn send(locale: Locale, target: &str) -> String {
    sentence!(locale, "{target} send", "{target} 센드")
}

pub(crate) fn edit(locale: Locale, parameter: &str, value: &str) -> String {
    sentence!(
        locale,
        "Edit {parameter}: {value}…",
        "{parameter} 편집: {value}…"
    )
}

pub(crate) fn allowed(
    locale: Locale,
    min: f32,
    max: f32,
    unit: &str,
    integral: bool,
    invalid: bool,
) -> String {
    match (invalid, integral) {
        (false, _) => sentence!(
            locale,
            "Range: {min} to {max}{unit}",
            "범위: {min}~{max}{unit}"
        ),
        (true, false) => sentence!(
            locale,
            "Enter a number from {min} to {max}{unit}.",
            "{min}~{max}{unit} 범위의 숫자를 입력하세요."
        ),
        (true, true) => sentence!(
            locale,
            "Enter a whole number from {min} to {max}{unit}.",
            "{min}~{max}{unit} 범위의 정수를 입력하세요."
        ),
    }
}
