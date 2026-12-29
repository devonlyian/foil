use super::{Locale, catalog, sentence};

catalog! { "reference":
    pub(crate) const REFERENCE = "Reference", "레퍼런스";
    pub(crate) const NONE = "No reference", "레퍼런스 없음";
    pub(crate) const ADD = "Add…", "추가…";
    pub(crate) const REMOVE = "Remove", "빼기";
    pub(crate) const REMOVE_HELP =
        "Removes it from the project. The file stays.",
        "프로젝트에서 뺍니다. 파일은 그대로 남습니다.";
    pub(crate) const PICKER = "Choose a reference", "레퍼런스 파일 선택";
    pub(crate) const OPENING = "Opening the reference…", "레퍼런스를 여는 중…";
    pub(crate) const OPEN_FAILED =
        "Could not open the reference.",
        "레퍼런스를 열지 못했습니다.";
    pub(crate) const NOT_ADDED =
        "Could not change the references.",
        "레퍼런스 목록을 바꾸지 못했습니다.";
    pub(crate) const NEEDS_ANALYSIS =
        "Analyze the song to compare.",
        "비교하려면 곡을 분석하세요.";
    pub(crate) const MIX = "Mix", "믹스";
    pub(crate) const WHOLE =
        "Whole song and whole reference",
        "곡 전체와 레퍼런스 전체";
    const PASSAGE =
        "Loop and {length} of the reference from {start}",
        "루프와 레퍼런스의 {start}부터 {length}";
    pub(crate) const MEASURING = "Measuring…", "재는 중…";
    const ROW =
        "{name}: mix {mix}, reference {reference}",
        "{name}: 믹스 {mix}, 레퍼런스 {reference}";
    pub(crate) const BALANCE =
        "Tonal balance · mix − reference",
        "음색 균형 · 믹스 − 레퍼런스";
    pub(crate) const BALANCE_HELP =
        "Compares each octave's share of the sound, so loudness does not count. Above the line, the mix has more.",
        "대역마다 차지하는 비중을 비교하므로 음량은 영향을 주지 않습니다. 선 위는 믹스가 더 많은 대역입니다.";
    const OCTAVE =
        "{difference} dB · mix {mix}, reference {reference}",
        "{difference} dB · 믹스 {mix}, 레퍼런스 {reference}";
    pub(crate) const START = "Compare from", "비교 시작 위치";
    pub(crate) const A_MIX = "A Mix", "A 믹스";
    pub(crate) const B_REFERENCE = "B Reference", "B 레퍼런스";
    pub(crate) const PREPARING = "Preparing…", "준비하는 중…";
    pub(crate) const UNMATCHED =
        "The loudness cannot be matched here. Choose a longer passage with sound.",
        "이 구간은 음량을 맞출 수 없습니다. 소리가 있는 더 긴 구간을 고르세요.";
    pub(crate) const NO_CLIPS =
        "The song has no clips here.",
        "이 구간에는 곡의 클립이 없습니다.";
}

pub(crate) fn passage(locale: Locale, start: &str, length: &str) -> String {
    sentence!(locale, PASSAGE, start, length)
}

pub(crate) fn row(locale: Locale, name: &str, mix: &str, reference: &str) -> String {
    sentence!(locale, ROW, name, mix, reference)
}

pub(crate) fn octave(locale: Locale, difference: &str, mix: &str, reference: &str) -> String {
    sentence!(locale, OCTAVE, difference, mix, reference)
}
