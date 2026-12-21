use super::{Locale, Message, sentence};

pub(crate) const CONFIRM: Message = Message::new("Set value", "값 설정");
pub(crate) const CANCEL: Message = Message::new("Cancel", "취소");
pub(crate) const GAIN: Message = Message::new("Gain", "게인");
pub(crate) const CLIP_GAIN: Message = Message::new("Clip gain", "클립 게인");
pub(crate) const PAN: Message = Message::new("Pan", "팬");
pub(crate) const VELOCITY: Message = Message::new("Velocity scale", "벨로시티 배율");
pub(crate) const FADE_IN: Message = Message::new("Fade in", "페이드 인");
pub(crate) const FADE_OUT: Message = Message::new("Fade out", "페이드 아웃");
pub(crate) const CROSSFADE: Message = Message::new("Crossfade", "크로스페이드");
pub(crate) const FADE_REMOVAL: Message = Message::new(
    "This edit replaces or shortens existing fades.",
    "기존 페이드를 교체하거나 줄이는 편집입니다.",
);
pub(crate) const HARD_CUT: Message = Message::new(
    "Some comp boundaries have no shared fade room. Those cuts stay unblended.",
    "일부 컴프 경계에는 페이드에 쓸 공통 소스 여유가 없어 전환을 적용하지 않았습니다.",
);
pub(crate) const MS_INPUT: Message = Message::new(
    "Enter a duration in milliseconds.",
    "길이를 밀리초로 입력하세요.",
);

pub(crate) fn affected_fades(locale: Locale, clips: &str) -> String {
    sentence!(
        locale,
        "Existing fades will change on: {clips}.",
        "기존 페이드가 바뀌는 클립: {clips}."
    )
}

pub(crate) fn fade_limit(locale: Locale, ms: f64) -> String {
    sentence!(locale, "Maximum: {ms:.3} ms", "최대 길이: {ms:.3} ms")
}

pub(crate) fn parameter(target: &str, name: &str) -> String {
    format!("{target} · {name}")
}

pub(crate) fn send(locale: Locale, target: &str) -> String {
    sentence!(locale, "{target} send", "{target} 센드")
}

pub(crate) fn send_pan(locale: Locale, target: &str) -> String {
    sentence!(locale, "{target} send pan", "{target} 센드 팬")
}

pub(crate) fn allowed_send(locale: Locale, min: f32, max: f32, invalid: bool) -> String {
    if invalid {
        sentence!(
            locale,
            "Enter −∞ or a number from {min} to {max} dB.",
            "−∞ 또는 {min}~{max} dB 범위의 숫자를 입력하세요."
        )
    } else {
        sentence!(
            locale,
            "Range: −∞ or {min} to {max} dB",
            "범위: −∞ 또는 {min}~{max} dB"
        )
    }
}

pub(crate) fn edit(locale: Locale, parameter: &str, value: &str) -> String {
    sentence!(
        locale,
        "Edit {parameter}: {value}…",
        "{parameter} 편집: {value}…"
    )
}

pub(crate) fn reading_automation(locale: Locale, base: &str) -> String {
    sentence!(
        locale,
        "Reading automation · Base {base}",
        "자동화 읽기 · 기본값 {base}"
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
