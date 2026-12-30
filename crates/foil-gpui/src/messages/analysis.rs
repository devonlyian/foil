use std::ops::Range;

use foil_project::time::TempoMap;

use super::{Locale, catalog, sentence, transport::loop_position};

catalog! { "analysis":
    pub(crate) const ANALYZE = "Analyze", "분석 시작";
    pub(crate) const CANCEL_ANALYSIS = "Cancel analysis", "분석 취소";
    const PROGRESS = "Analyzing… {percent}%", "분석 중… {percent}%";
    pub(crate) const STALE =
        "The song has changed since this analysis.",
        "분석한 뒤 곡이 바뀌었습니다.";
    pub(crate) const EMPTY = "Add a clip to analyze.", "분석하려면 먼저 클립을 추가하세요.";
    pub(crate) const INTRO =
        "Measures loudness, peaks, stereo and frequency balance of the mix and every channel you hear.",
        "믹스와 들리는 모든 채널의 음량, 피크, 스테레오, 대역 균형을 잽니다.";
    pub(crate) const MASTER_MUTED =
        "Master is muted. Unmute it before analyzing.",
        "마스터가 뮤트되어 있습니다. 뮤트를 해제하고 분석하세요.";
    pub(crate) const MISSING_MEDIA =
        "Media is missing. Locate it from the Project menu before analyzing.",
        "누락된 미디어가 있습니다. 프로젝트 메뉴에서 찾은 뒤 분석하세요.";
    pub(crate) const FAILED = "Could not analyze the song.", "곡을 분석하지 못했습니다.";
    pub(crate) const CHANNELS = "Measured channels", "측정한 채널";
    pub(crate) const CHANNEL = "Channel", "채널";
    pub(crate) const INTEGRATED = "Integrated", "통합";
    pub(crate) const SHORT_TERM = "Short-term max", "단기 최대";
    pub(crate) const TRUE_PEAK = "True peak", "트루 피크";
    pub(crate) const RMS = "RMS", "RMS";
    pub(crate) const CREST = "Crest factor", "크레스트 팩터";
    pub(crate) const CORRELATION = "Correlation", "상관도";
    pub(crate) const LOWEST_CORRELATION = "Min correlation", "최저 상관도";
    pub(crate) const WIDTH = "Width", "폭";
    pub(crate) const WIDTH_HELP =
        "0 % is mono. 50 % is unrelated left and right.",
        "0 %는 모노, 50 %는 좌우가 서로 무관한 소리입니다.";
    pub(crate) const OVERS = "Over 0 dBFS", "0 dBFS 초과";
    const OVERS_FOUND = "{count} found", "{count}곳";
    const GO_TO = "Go to {position}", "{position} 위치로 이동";
    pub(crate) const MASKED = "Masked", "가려짐";
    pub(crate) const MASKING = "Masking · estimate", "마스킹 · 추정";
    pub(crate) const MASKING_HELP =
        "How much of this channel the others that play into the same output cover, by a model of hearing. Panning them apart lowers it.",
        "같은 출력으로 나가는 다른 채널에 가려지는 비율을 청각 모델로 추정한 값입니다. 좌우로 벌리면 줄어듭니다.";
    const MASKED_BY = "By {name}", "{name}에 가려짐";
    const MASKED_PASSAGE =
        "Masked by {name}, {start} – {end}",
        "{name}에 가려짐, {start} – {end}";
    pub(crate) const NOTHING_TO_COMPARE =
        "No other channel plays into the same output.",
        "같은 출력으로 나가는 다른 채널이 없습니다.";
    const OCTAVE_MASKED = "{level} · {percent} % masked", "{level} · {percent} % 가려짐";
    pub(crate) const LOUDNESS_GRAPH = "Short-term loudness", "단기 라우드니스";
    pub(crate) const TOO_SHORT =
        "Shorter than 3 seconds, so there is no short-term loudness.",
        "3초보다 짧아 단기 라우드니스를 잴 수 없습니다.";
    pub(crate) const OCTAVES = "Energy by octave", "대역별 에너지";
    pub(crate) const NOT_MEASURABLE = "Not measurable", "측정할 수 없음";
}

pub(crate) fn progress(locale: Locale, done_frames: u64, total_frames: u64) -> String {
    let percent = done_frames * 100 / total_frames.max(1);
    sentence!(locale, PROGRESS, percent)
}

pub(crate) fn overs_found(locale: Locale, count: usize) -> String {
    sentence!(locale, OVERS_FOUND, count)
}

pub(crate) fn masked_by(locale: Locale, name: &str) -> String {
    sentence!(locale, MASKED_BY, name)
}

pub(crate) fn masked_passage(
    locale: Locale,
    tempo: &TempoMap,
    name: &str,
    beats: &Range<f64>,
) -> String {
    let start = loop_position(tempo, beats.start);
    let end = loop_position(tempo, beats.end);
    sentence!(locale, MASKED_PASSAGE, name, start, end)
}

pub(crate) fn octave_masked(locale: Locale, level: &str, percent: f32) -> String {
    let percent = percent.round();
    sentence!(locale, OCTAVE_MASKED, level, percent)
}

pub(crate) fn go_to(locale: Locale, position: &str) -> String {
    sentence!(locale, GO_TO, position)
}
