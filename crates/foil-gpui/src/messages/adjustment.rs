pub(crate) const CONFIRM: &str = "Set value";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const GAIN: &str = "Gain";
pub(crate) const CLIP_GAIN: &str = "Clip gain";
pub(crate) const PAN: &str = "Pan";
pub(crate) const VELOCITY: &str = "Velocity scale";

pub(crate) fn parameter(target: &str, name: &str) -> String {
    format!("{target} · {name}")
}

pub(crate) fn send(target: &str) -> String {
    format!("{target} send")
}

pub(crate) fn edit(parameter: &str, value: &str) -> String {
    format!("Edit {parameter}: {value}…")
}

pub(crate) fn allowed(min: f32, max: f32, unit: &str, integral: bool, invalid: bool) -> String {
    match (invalid, integral) {
        (false, _) => format!("Range: {min} to {max}{unit}"),
        (true, false) => format!("Enter a number from {min} to {max}{unit}."),
        (true, true) => format!("Enter a whole number from {min} to {max}{unit}."),
    }
}
