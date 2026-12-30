//! Copy of tempo detection and extraction review.

use super::{Locale, catalog, sentence};

catalog! { "tempo_analysis":
    pub(crate) const DETECT_TITLE = "Fit file to song", "파일을 곡에 맞추기";
    pub(crate) const EXTRACT_TITLE = "Fit song to performance", "곡을 연주에 맞추기";
    pub(crate) const APPLY = "Apply", "적용";
    pub(crate) const RETRY = "Try again", "다시 시도";
    pub(crate) const MANUAL = "Enter manually…", "직접 입력…";
    const ANALYZING = "Analyzing… {percent}%", "분석 중… {percent}%";
    const SUMMARY = "{bpm} BPM · Confidence {confidence}%", "{bpm} BPM · 신뢰도 {confidence}%";
    const BEAT = "First downbeat: beat {beat} of {count}", "첫 강박: {count}박 중 {beat}번째";
    pub(crate) const PREVIOUS = "Previous beat", "이전 박";
    pub(crate) const NEXT = "Next beat", "다음 박";
    pub(crate) const CONFIRM = "Use this downbeat", "이 첫 박 사용";
    pub(crate) const CONFIRM_HINT =
        "The first downbeat is uncertain. Move it or confirm it before applying.",
        "첫 강박이 확실하지 않습니다. 옮기거나 확인한 뒤 적용하세요.";
    pub(crate) const HALF = "½× tempo", "½× 템포";
    pub(crate) const DOUBLE = "2× tempo", "2× 템포";
    pub(crate) const NUMERATOR = "Beats per bar", "마디당 박";
    pub(crate) const DENOMINATOR = "Beat unit", "박 단위";
    pub(crate) const PREVIOUS_BAR = "Earlier bar", "앞 마디";
    pub(crate) const NEXT_BAR = "Later bar", "뒤 마디";
    const BAR = "First downbeat lands on bar {bar}", "첫 강박 도착 마디: {bar}";
    const UNREACHABLE_BAR =
        "The first downbeat can't land on bar {bar}. Choose another bar or first downbeat.",
        "첫 강박은 {bar}마디에 놓을 수 없습니다. 다른 마디나 첫 박을 선택하세요.";
    const DETECT_METER = "The file is counted in {file}. The song stays in {song}.",
        "파일은 {file} 박자로 셉니다. 곡은 {song} 박자를 유지합니다.";
    const EXTRACT_METER =
        "The song is in {song} at bar {bar}. Extraction follows the song: each detected beat \
         becomes one song beat, and {chosen} only guides detection.",
        "{bar}마디의 곡 박자는 {song}입니다. 추출은 곡 박자를 따라 검출한 박 하나를 곡의 한 박으로 \
         놓으며, 선택한 {chosen} 박자는 검출에만 씁니다.";
    const SOURCE_CHANGED =
        "The audio file changed after the analysis, so nothing was applied: {reason}",
        "분석한 뒤 오디오 파일이 바뀌어 적용하지 않았습니다: {reason}";
    pub(crate) const WAVEFORM = "Waveform and detected beats", "파형과 검출한 박";
    const USES = "File tempo · Events: {events} · Tracks: {tracks}",
        "{tracks}개 트랙의 이벤트 {events}개에 파일 템포를 설정합니다.";
    const HIDDEN = "Frozen tracks with affected originals: {tracks}.",
        "프리즈한 트랙 {tracks}개의 숨은 원본에도 적용됩니다.";
    const REPLACES_FILE = "Replaces the current file tempo.", "기존 파일 템포를 교체합니다.";
    const CLIP_MOVES = "This clip moves from {from} s to {to} s.",
        "이 클립이 {from}초에서 {to}초로 이동합니다.";
    const CLIP_STAYS = "This clip stays where it is.", "이 클립의 위치는 그대로입니다.";
    const OTHERS_MOVE = "Other events that move or change length: {count}.",
        "그 밖에 이동하거나 길이가 바뀌는 이벤트: {count}개.";
    const POINTS = "Tempo points replaced: {replaced} · Total after extraction: {total}",
        "템포 점 {replaced}개를 교체하며, 적용 후 {total}개가 됩니다.";
    const SHIFT = "Positions after the performance move by {seconds} s.",
        "연주 이후의 위치가 {seconds}초 이동합니다.";
    const PINNED =
        "The reference event stays where it sounds now. Markers, meters and file tempo don't change.",
        "기준 이벤트는 지금 들리는 위치를 유지합니다. 마커, 박자, 파일 템포는 바뀌지 않습니다.";
    pub(crate) const CHANGED =
        "The song changed, so nothing was applied. Try again.",
        "곡이 바뀌어 적용하지 않았습니다. 다시 시도하세요.";
    pub(crate) const MISSING =
        "The audio file is missing. Locate it from the Project menu first.",
        "오디오 파일이 없습니다. 프로젝트 메뉴에서 먼저 찾으세요.";
    pub(crate) const UNMEASURABLE =
        "No steady beat could be found in this audio.",
        "이 오디오에서 일정한 박을 찾지 못했습니다.";
    pub(crate) const LIMIT =
        "This audio is too long to analyze. Use a shorter excerpt.",
        "분석하기에는 오디오가 너무 깁니다. 더 짧게 잘라 사용하세요.";
    pub(crate) const INVALID =
        "This clip or time signature can't be analyzed.",
        "이 클립 또는 박자로는 분석할 수 없습니다.";
    const SOURCE = "Analysis failed: {reason}", "분석하지 못했습니다: {reason}";
}

pub(crate) fn analyzing(locale: Locale, percent: u8) -> String {
    sentence!(locale, ANALYZING, percent)
}

pub(crate) fn summary(locale: Locale, bpm: f64, confidence: f64) -> String {
    let bpm = (bpm * 100.).round() / 100.;
    let confidence = (confidence.clamp(0., 1.) * 100.).round();
    sentence!(locale, SUMMARY, bpm, confidence)
}

pub(crate) fn beat(locale: Locale, beat: usize, count: usize) -> String {
    sentence!(locale, BEAT, beat, count)
}

pub(crate) fn bar(locale: Locale, bar: u64) -> String {
    sentence!(locale, BAR, bar)
}

pub(crate) fn unreachable_bar(locale: Locale, bar: u64) -> String {
    sentence!(locale, UNREACHABLE_BAR, bar)
}

fn signature((numerator, denominator): (u8, u8)) -> String {
    format!("{numerator}/{denominator}")
}

pub(crate) fn detect_meter(locale: Locale, file: (u8, u8), song: (u8, u8)) -> String {
    let (file, song) = (signature(file), signature(song));
    sentence!(locale, DETECT_METER, file, song)
}

pub(crate) fn extract_meter(locale: Locale, bar: u64, song: (u8, u8), chosen: (u8, u8)) -> String {
    let (song, chosen) = (signature(song), signature(chosen));
    sentence!(locale, EXTRACT_METER, song, bar, chosen)
}

/// Why the file of a finished review could not be applied.
pub(crate) fn source_failure(locale: Locale, error: &foil_audio::TempoError) -> String {
    match error {
        foil_audio::TempoError::Source(reason) => sentence!(locale, SOURCE_CHANGED, reason),
        error => failure(locale, error),
    }
}

/// What applying a detected file tempo changes.
#[derive(Clone, Copy)]
pub(crate) struct DetectImpact {
    pub(crate) events: usize,
    pub(crate) tracks: usize,
    pub(crate) frozen: usize,
    pub(crate) replaces: bool,
    /// Old and new start of the analyzed clip, in seconds, if it moves.
    pub(crate) moved: Option<(f64, f64)>,
    pub(crate) others: usize,
}

pub(crate) fn detect_impact(locale: Locale, impact: DetectImpact) -> String {
    let DetectImpact {
        events,
        tracks,
        frozen,
        replaces,
        moved,
        others,
    } = impact;
    let mut lines = vec![sentence!(locale, USES, events, tracks)];
    if frozen > 0 {
        lines.push(sentence!(locale, HIDDEN, tracks = frozen));
    }
    if replaces {
        lines.push(REPLACES_FILE.in_locale(locale).to_owned());
    }
    lines.push(match moved {
        Some((from, to)) => {
            let (from, to) = (format!("{from:.2}"), format!("{to:.2}"));
            sentence!(locale, CLIP_MOVES, from, to)
        }
        None => CLIP_STAYS.in_locale(locale).to_owned(),
    });
    if others > 0 {
        lines.push(sentence!(locale, OTHERS_MOVE, count = others));
    }
    lines.join("\n")
}

pub(crate) fn extract_impact(
    locale: Locale,
    replaced: usize,
    total: usize,
    shift_seconds: f64,
    others: usize,
) -> String {
    let seconds = format!("{shift_seconds:+.2}");
    let mut lines = vec![
        sentence!(locale, POINTS, replaced, total),
        sentence!(locale, SHIFT, seconds),
    ];
    if others > 0 {
        lines.push(sentence!(locale, OTHERS_MOVE, count = others));
    }
    lines.push(PINNED.in_locale(locale).to_owned());
    lines.join("\n")
}

pub(crate) fn failure(locale: Locale, error: &foil_audio::TempoError) -> String {
    use foil_audio::TempoError;
    let message = match error {
        TempoError::Missing => MISSING,
        TempoError::Unmeasurable => UNMEASURABLE,
        TempoError::Limit => LIMIT,
        TempoError::Invalid => INVALID,
        // A cancelled job never reports back.
        TempoError::Cancelled => CHANGED,
        TempoError::Source(reason) => return sentence!(locale, SOURCE, reason),
    };
    message.in_locale(locale).to_owned()
}
