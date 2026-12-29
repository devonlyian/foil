//! Copy of the built-in effect windows. Parameter names are stored in English and translated here.

use super::{Locale, Message, catalog, sentence};
use foil_project::session::effects::{BuiltInEffect, EffectParameter};

catalog! { "equalizer":
    pub(crate) const BYPASS = "Bypass", "우회";
    pub(crate) const BYPASSED = "Bypassed", "우회 중";
    pub(crate) const ADD_BAND = "Add band", "밴드 추가";
    pub(crate) const NO_FREE_BAND = "All bands are in use.", "모든 밴드를 사용 중입니다.";
    pub(crate) const DELETE_BAND = "Delete band", "밴드 삭제";
    pub(crate) const BAND_ON = "Band on", "밴드 켜짐";
    pub(crate) const BAND_OFF = "Band off", "밴드 꺼짐";
    pub(crate) const RANGE = "Display range", "표시 범위";
    pub(crate) const SPECTRUM_OFF = "Spectrum: off", "스펙트럼: 끔";
    pub(crate) const SPECTRUM_OUTPUT = "Spectrum: post", "스펙트럼: 후";
    pub(crate) const SPECTRUM_BOTH = "Spectrum: pre + post", "스펙트럼: 전+후";
    pub(crate) const COMPARE_WITH = "Compare with…", "비교 대상…";
    pub(crate) const COMPARE_TITLE = "Compare with", "비교 대상";
    pub(crate) const COMPARE_SELECTED = "Compare: {name}", "비교: {name}";
    pub(crate) const COMPARE_NONE = "None", "없음";
    pub(crate) const COMPARE_HELP =
        "Overlay another track’s spectrum as a dashed line.",
        "다른 트랙의 스펙트럼을 점선으로 겹쳐 봅니다.";
    pub(crate) const COMPARISON_SPECTRUM = "Comparison spectrum", "비교 스펙트럼";
    pub(crate) const POSSIBLE_MASKING = "Possible masking", "겹칠 수 있음";
    pub(crate) const MASKING_HELP =
        "Marked bands are loud in both spectra. This is a hint, not a measurement.",
        "표시된 대역은 두 스펙트럼 모두 큽니다. 측정이 아니라 단서입니다.";
    pub(crate) const NO_BAND_SELECTED =
        "Select a band, or double-click the graph to add one.",
        "밴드를 선택하거나 그래프를 두 번 클릭해 추가하세요.";
    pub(crate) const EQ_GRAPH = "EQ response", "EQ 응답";
    pub(crate) const EQ_GRAPH_EMPTY = "Double-click to add a band", "두 번 클릭해 밴드 추가";
    pub(crate) const CHANNEL_RESPONSES = "Channel responses", "채널별 응답";
    pub(crate) const DYNAMIC_REACH = "Dynamic range end", "다이내믹 범위 끝";
    pub(crate) const BAND_TITLE = "Band {number}", "밴드 {number}";
    pub(crate) const BAND_NAME = "Band {number}, {shape}", "밴드 {number}, {shape}";
    pub(crate) const BAND_NAME_OFF = "{name}, off", "{name}, 꺼짐";
    pub(crate) const AUTOMATION_LOCKED = "{names} follows automation", "{names}: 자동화가 제어 중";
    pub(crate) const BAND_PARAMETER = "Band {number} {name}", "밴드 {number} {name}";
    pub(crate) const CHOICE = "{name}: {value}", "{name}: {value}";
    pub(crate) const OUTPUT_GAIN = "Output gain", "출력 게인";
    pub(crate) const PHASE = "Phase", "위상";
    pub(crate) const ZERO_LATENCY = "Zero latency", "지연 없음";
    pub(crate) const LINEAR_PHASE = "Linear phase", "선형 위상";
    pub(crate) const LATENCY = "Latency", "지연 시간";
    pub(crate) const STATE = "State", "상태";
    pub(crate) const SHAPE = "Shape", "종류";
    pub(crate) const FREQUENCY = "Frequency", "주파수";
    pub(crate) const GAIN = "Gain", "게인";
    pub(crate) const INPUT = "Input", "입력";
    pub(crate) const Q = "Q", "Q";
    pub(crate) const SLOPE = "Slope", "기울기";
    pub(crate) const PLACEMENT = "Placement", "위치";
    pub(crate) const DYNAMIC_RANGE = "Dynamic range", "다이내믹 범위";
    pub(crate) const BELL = "Bell", "벨";
    pub(crate) const LOW_SHELF = "Low shelf", "로우셸프";
    pub(crate) const HIGH_SHELF = "High shelf", "하이셸프";
    pub(crate) const LOW_CUT = "Low cut", "로우컷";
    pub(crate) const HIGH_CUT = "High cut", "하이컷";
    pub(crate) const NOTCH = "Notch", "노치";
    pub(crate) const BAND_PASS = "Band pass", "밴드패스";
    pub(crate) const TILT = "Tilt", "틸트";
    pub(crate) const SLOPE_12 = "12 dB/oct", "12 dB/oct";
    pub(crate) const SLOPE_24 = "24 dB/oct", "24 dB/oct";
    pub(crate) const SLOPE_36 = "36 dB/oct", "36 dB/oct";
    pub(crate) const SLOPE_48 = "48 dB/oct", "48 dB/oct";
    pub(crate) const SLOPE_72 = "72 dB/oct", "72 dB/oct";
    pub(crate) const SLOPE_96 = "96 dB/oct", "96 dB/oct";
    pub(crate) const STEREO = "Stereo", "스테레오";
    pub(crate) const LEFT = "Left", "왼쪽";
    pub(crate) const RIGHT = "Right", "오른쪽";
    pub(crate) const MID = "Mid", "미드";
    pub(crate) const SIDE = "Side", "사이드";
    pub(crate) const THRESHOLD = "Threshold", "스레숄드";
    pub(crate) const RATIO = "Ratio", "비율";
    pub(crate) const ATTACK = "Attack", "어택";
    pub(crate) const RELEASE = "Release", "릴리스";
    pub(crate) const KNEE = "Knee", "니";
    pub(crate) const MAKEUP = "Makeup", "메이크업";
    pub(crate) const MIX = "Mix", "믹스";
    pub(crate) const DETECTOR_LOW_CUT = "Detector low cut", "감지 로우컷";
    pub(crate) const DETECTOR_HIGH_CUT = "Detector high cut", "감지 하이컷";
    pub(crate) const HOLD = "Hold", "홀드";
    pub(crate) const REDUCTION_RANGE = "Range", "범위";
    pub(crate) const LOOK_AHEAD = "Look-ahead", "룩어헤드";
    pub(crate) const LOOK_AHEAD_BUTTON = "Look-ahead 2 ms", "룩어헤드 2 ms";
    pub(crate) const LOOK_AHEAD_OFF = "Look-ahead off", "룩어헤드 끔";
    pub(crate) const LOOK_AHEAD_ON = "Look-ahead on", "룩어헤드 켬";
    pub(crate) const LISTEN = "Listen", "감지음 듣기";
    pub(crate) const LISTEN_HELP =
        "Hear only what this effect reacts to. Turns off when the window closes.",
        "이 이펙트가 감지하는 소리만 듣습니다. 창을 닫으면 꺼집니다.";
    pub(crate) const GATE_CURVE = "Gate curve", "게이트 곡선";
    pub(crate) const WIDE = "Wide", "넓게";
    pub(crate) const NARROW = "Narrow", "좁게";
    pub(crate) const DE_ESSING_CURVE = "De-essing curve", "디에싱 곡선";
    pub(crate) const COMPRESSION_CURVE = "Compression curve", "압축 곡선";
    pub(crate) const GAIN_REDUCTION = "Gain reduction", "게인 감쇄";
    pub(crate) const CEILING = "Ceiling", "실링";
    pub(crate) const INPUT_TRUE_PEAK = "Input true peak", "입력 트루 피크";
    pub(crate) const OUTPUT_TRUE_PEAK = "Output true peak", "출력 트루 피크";
    pub(crate) const QUALITY = "Quality", "품질";
    pub(crate) const STANDARD_QUALITY = "Standard 8×", "표준 8×";
    pub(crate) const HIGH_QUALITY = "High Quality 16×", "고품질 16×";
    pub(crate) const SIZE = "Size", "크기";
    pub(crate) const DECAY = "Decay", "디케이";
    pub(crate) const PRE_DELAY = "Pre-delay", "프리딜레이";
    pub(crate) const DAMPING = "Damping", "댐핑";
    pub(crate) const WIDTH = "Width", "폭";
    pub(crate) const NOTE = "Note", "음표";
    pub(crate) const TIME = "Time", "시간";
    pub(crate) const FEEDBACK = "Feedback", "피드백";
    pub(crate) const MODE = "Mode", "방식";
    pub(crate) const PING_PONG = "Ping-pong", "핑퐁";
    pub(crate) const NOTE_FREE = "Free", "자유";
    pub(crate) const NOTE_32 = "1/32", "1/32";
    pub(crate) const NOTE_16T = "1/16T", "1/16T";
    pub(crate) const NOTE_16 = "1/16", "1/16";
    pub(crate) const NOTE_8T = "1/8T", "1/8T";
    pub(crate) const NOTE_16D = "1/16D", "1/16D";
    pub(crate) const NOTE_8 = "1/8", "1/8";
    pub(crate) const NOTE_4T = "1/4T", "1/4T";
    pub(crate) const NOTE_8D = "1/8D", "1/8D";
    pub(crate) const NOTE_4 = "1/4", "1/4";
    pub(crate) const NOTE_2T = "1/2T", "1/2T";
    pub(crate) const NOTE_4D = "1/4D", "1/4D";
    pub(crate) const NOTE_2 = "1/2", "1/2";
    pub(crate) const NOTE_2D = "1/2D", "1/2D";
    pub(crate) const NOTE_1 = "1/1", "1/1";
    pub(crate) const STANDARD_QUALITY_WARNING =
        "Peaks near Nyquist may exceed the ceiling. Use High Quality for export.",
        "나이퀴스트 근처 피크는 실링을 넘을 수 있습니다. 내보낼 때는 고품질을 사용하세요.";
}

/// In the order of the Shape parameter's values.
pub(crate) const SHAPES: [Message; 8] = [
    BELL, LOW_SHELF, HIGH_SHELF, LOW_CUT, HIGH_CUT, NOTCH, BAND_PASS, TILT,
];
/// In the order of the Slope parameter's values.
pub(crate) const SLOPES: [Message; 6] =
    [SLOPE_12, SLOPE_24, SLOPE_36, SLOPE_48, SLOPE_72, SLOPE_96];
/// In the order of the Placement parameter's values.
pub(crate) const PLACEMENTS: [Message; 5] = [STEREO, LEFT, RIGHT, MID, SIDE];

/// In the order of the Phase parameter's values.
pub(crate) const PHASES: [Message; 2] = [ZERO_LATENCY, LINEAR_PHASE];

/// In the order of the limiter's Quality parameter's values.
pub(crate) const QUALITIES: [Message; 2] = [STANDARD_QUALITY, HIGH_QUALITY];

/// In the order of the gate's Look-ahead parameter's values.
pub(crate) const LOOK_AHEADS: [Message; 2] = [LOOK_AHEAD_OFF, LOOK_AHEAD_ON];

/// In the order of the de-esser's Shape parameter's values.
pub(crate) const DE_ESSER_SHAPES: [Message; 2] = [WIDE, NARROW];

/// In the order of the delay's Note parameter's values.
pub(crate) const NOTES: [Message; 15] = [
    NOTE_FREE, NOTE_32, NOTE_16T, NOTE_16, NOTE_8T, NOTE_16D, NOTE_8, NOTE_4T, NOTE_8D, NOTE_4,
    NOTE_2T, NOTE_4D, NOTE_2, NOTE_2D, NOTE_1,
];
/// In the order of the delay's Mode parameter's values.
pub(crate) const DELAY_MODES: [Message; 2] = [STEREO, PING_PONG];

/// The translated name of a value that is a mode rather than a number.
pub(crate) fn mode_name(
    locale: Locale,
    parameter: EffectParameter,
    value: f32,
) -> Option<&'static str> {
    let modes: &[Message] = match (parameter.effect(), parameter.band(), parameter.address()) {
        (BuiltInEffect::Equalizer, None, 1) => &PHASES,
        (BuiltInEffect::Gate, _, 7) => &LOOK_AHEADS,
        (BuiltInEffect::DeEsser, _, 3) => &DE_ESSER_SHAPES,
        (BuiltInEffect::Limiter, _, 3) => &QUALITIES,
        (BuiltInEffect::Delay, _, 0) => &NOTES,
        (BuiltInEffect::Delay, _, 3) => &DELAY_MODES,
        _ => return None,
    };
    modes.get(value as usize).map(|mode| mode.in_locale(locale))
}

/// A parameter's translated name without its band.
pub(crate) fn parameter_name(locale: Locale, parameter: EffectParameter) -> String {
    // Each list is in address order.
    let message = match (parameter.effect(), parameter.band()) {
        (BuiltInEffect::Equalizer, None) => [OUTPUT_GAIN, PHASE][parameter.address() as usize],
        (BuiltInEffect::Equalizer, Some(_)) => [
            STATE,
            SHAPE,
            FREQUENCY,
            GAIN,
            Q,
            SLOPE,
            PLACEMENT,
            DYNAMIC_RANGE,
            THRESHOLD,
            ATTACK,
            RELEASE,
        ][(parameter.address() % 32) as usize],
        (BuiltInEffect::Compressor, _) => [
            THRESHOLD,
            RATIO,
            ATTACK,
            RELEASE,
            KNEE,
            MAKEUP,
            MIX,
            DETECTOR_LOW_CUT,
        ][parameter.address() as usize],
        (BuiltInEffect::Gate, _) => [
            THRESHOLD,
            REDUCTION_RANGE,
            ATTACK,
            HOLD,
            RELEASE,
            DETECTOR_LOW_CUT,
            DETECTOR_HIGH_CUT,
            LOOK_AHEAD,
        ][parameter.address() as usize],
        (BuiltInEffect::DeEsser, _) => {
            [FREQUENCY, THRESHOLD, REDUCTION_RANGE, SHAPE][parameter.address() as usize]
        }
        (BuiltInEffect::Limiter, _) => {
            [GAIN, CEILING, RELEASE, QUALITY, INPUT][parameter.address() as usize]
        }
        (BuiltInEffect::Reverb, _) => [
            SIZE, DECAY, PRE_DELAY, DAMPING, LOW_CUT, HIGH_CUT, WIDTH, MIX,
        ][parameter.address() as usize],
        (BuiltInEffect::Delay, _) => {
            [NOTE, TIME, FEEDBACK, MODE, LOW_CUT, HIGH_CUT, MIX][parameter.address() as usize]
        }
    };
    message.in_locale(locale).to_owned()
}

/// A parameter's translated name, with its band when it has one.
pub(crate) fn control_name(locale: Locale, parameter: EffectParameter) -> String {
    let mut name = parameter_name(locale, parameter);
    let Some(band) = parameter.band() else {
        return name;
    };
    // English uses sentence case inside the longer name; "Q" is a symbol and keeps its case.
    if locale == Locale::En && name.len() > 1 {
        name.make_ascii_lowercase();
    }
    sentence!(locale, BAND_PARAMETER, number = band + 1, name)
}

/// `number` counts from 1.
pub(crate) fn band_title(locale: Locale, number: usize) -> String {
    sentence!(locale, BAND_TITLE, number)
}

/// `number` counts from 1 and `shape` is the Shape parameter's value.
pub(crate) fn band_name(locale: Locale, number: usize, shape: u8) -> String {
    let mut shape = SHAPES[usize::from(shape)].in_locale(locale).to_owned();
    if locale == Locale::En {
        shape.make_ascii_lowercase();
    }
    sentence!(locale, BAND_NAME, number, shape)
}

pub(crate) fn band_off(locale: Locale, name: &str) -> String {
    sentence!(locale, BAND_NAME_OFF, name)
}

pub(crate) fn automation_locked(locale: Locale, names: &str) -> String {
    sentence!(locale, AUTOMATION_LOCKED, names)
}

/// The comparison selector's text once a track is chosen.
pub(crate) fn compare_selected(locale: Locale, name: &str) -> String {
    sentence!(locale, COMPARE_SELECTED, name)
}

pub(crate) fn choice(locale: Locale, name: &str, value: &str) -> String {
    sentence!(locale, CHOICE, name, value)
}
