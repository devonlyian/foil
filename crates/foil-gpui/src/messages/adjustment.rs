use foil_project::session::effects::EffectParameter;

use super::{Locale, catalog, sentence};

catalog! { "adjustment":
    pub(crate) const CONFIRM = "Set value", "값 설정";
    pub(crate) const CANCEL = "Cancel", "취소";
    pub(crate) const GAIN = "Gain", "게인";
    pub(crate) const CLIP_GAIN = "Clip gain", "클립 게인";
    pub(crate) const PAN = "Pan", "팬";
    pub(crate) const VELOCITY = "Velocity scale", "벨로시티 배율";
    pub(crate) const FADE_IN = "Fade in", "페이드 인";
    pub(crate) const FADE_OUT = "Fade out", "페이드 아웃";
    pub(crate) const CROSSFADE = "Crossfade", "크로스페이드";
    pub(crate) const FADE_REMOVAL =
        "This edit replaces or shortens existing fades.",
        "기존 페이드를 교체하거나 줄이는 편집입니다.";
    pub(crate) const HARD_CUT =
        "Some comp boundaries have no shared fade room. Those cuts stay unblended.",
        "일부 컴프 경계에는 페이드에 쓸 공통 소스 여유가 없어 전환을 적용하지 않았습니다.";
    pub(crate) const MS_INPUT =
        "Enter a duration in milliseconds.",
        "길이를 밀리초로 입력하세요.";
    pub(crate) const AFFECTED_FADES =
        "Existing fades will change on: {clips}.",
        "기존 페이드가 바뀌는 클립: {clips}.";
    pub(crate) const FADE_LIMIT = "Maximum: {ms} ms", "최대 길이: {ms} ms";
    pub(crate) const SEND_NAME = "{target} send", "{target} 센드";
    pub(crate) const SEND_PAN_NAME = "{target} send pan", "{target} 센드 팬";
    pub(crate) const INVALID_SEND_LEVEL =
        "Enter −∞ or a number from {min} to {max} dB.",
        "−∞ 또는 {min}~{max} dB 범위의 숫자를 입력하세요.";
    pub(crate) const SEND_LEVEL_RANGE =
        "Range: −∞ or {min} to {max} dB",
        "범위: −∞ 또는 {min}~{max} dB";
    pub(crate) const EDIT_VALUE = "Edit {parameter}: {value}…", "{parameter} 편집: {value}…";
    pub(crate) const READING_AUTOMATION =
        "Reading automation · Base {base}",
        "자동화 읽기 · 기본값 {base}";
    pub(crate) const VALUE_RANGE = "Range: {min} to {max}{unit}", "범위: {min}~{max}{unit}";
    pub(crate) const INVALID_NUMBER =
        "Enter a number from {min} to {max}{unit}.",
        "{min}~{max}{unit} 범위의 숫자를 입력하세요.";
    pub(crate) const INVALID_WHOLE_NUMBER =
        "Enter a whole number from {min} to {max}{unit}.",
        "{min}~{max}{unit} 범위의 정수를 입력하세요.";
}

pub(crate) fn affected_fades(locale: Locale, clips: &str) -> String {
    sentence!(locale, AFFECTED_FADES, clips)
}

pub(crate) fn fade_limit(locale: Locale, ms: f64) -> String {
    sentence!(locale, FADE_LIMIT, ms = format_args!("{ms:.3}"))
}

pub(crate) fn parameter(target: &str, name: &str) -> String {
    format!("{target} · {name}")
}

/// A built-in effect's value, with the typographic minus and a sign on boosts.
pub(crate) fn effect_value(parameter: EffectParameter, value: f32, units: bool) -> String {
    let unit = parameter.spec().unit;
    let sign = if value < 0. {
        "−"
    } else if value > 0. && unit == "dB" {
        "+"
    } else {
        ""
    };
    let magnitude = value.abs();
    let (number, unit) = match unit {
        "Hz" if magnitude >= 1_000. => ((magnitude / 1_000.).to_string(), "kHz"),
        "dB" => (format!("{magnitude:.1}"), unit),
        _ => (magnitude.to_string(), unit),
    };
    match unit {
        "" => format!("{sign}{number}"),
        "%" if units => format!("{sign}{number}%"),
        unit if units => format!("{sign}{number} {unit}"),
        "kHz" => format!("{sign}{number}k"),
        _ => format!("{sign}{number}"),
    }
}

pub(crate) fn send(locale: Locale, target: &str) -> String {
    sentence!(locale, SEND_NAME, target)
}

pub(crate) fn send_pan(locale: Locale, target: &str) -> String {
    sentence!(locale, SEND_PAN_NAME, target)
}

pub(crate) fn allowed_send(locale: Locale, min: f32, max: f32, invalid: bool) -> String {
    if invalid {
        sentence!(locale, INVALID_SEND_LEVEL, min, max)
    } else {
        sentence!(locale, SEND_LEVEL_RANGE, min, max)
    }
}

pub(crate) fn edit(locale: Locale, parameter: &str, value: &str) -> String {
    sentence!(locale, EDIT_VALUE, parameter, value)
}

pub(crate) fn reading_automation(locale: Locale, base: &str) -> String {
    sentence!(locale, READING_AUTOMATION, base)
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
        (false, _) => sentence!(locale, VALUE_RANGE, min, max, unit),
        (true, false) => sentence!(locale, INVALID_NUMBER, min, max, unit),
        (true, true) => sentence!(locale, INVALID_WHOLE_NUMBER, min, max, unit),
    }
}
