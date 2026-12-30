use foil_project::session::midi::smf::{MidiFileError, MidiImportSummary};

use super::{Locale, Message, catalog, display_path, sentence};

catalog! { "midi_file":
    pub const IMPORT_MENU = "Import MIDI…", "MIDI 가져오기…";
    pub const EXPORT_MENU = "Export MIDI…", "MIDI 내보내기…";
    pub const IMPORT_PICKER = "Choose MIDI files", "MIDI 파일 선택";
    pub const IMPORT_TITLE = "Import MIDI", "MIDI 가져오기";
    pub const CHECKING = "Reading MIDI…", "MIDI 읽는 중…";
    pub const MIXED_DROP = "Drop audio and MIDI files separately.", "오디오와 MIDI 파일을 따로 놓아 주세요.";
    pub const FILENAME = "MIDI file", "MIDI 파일";
    pub const IMPORT_FAILED = "Couldn’t import MIDI.", "MIDI를 가져올 수 없습니다.";
    pub const EXPORT_FAILED = "Couldn’t export MIDI.", "MIDI를 내보낼 수 없습니다.";
    pub const CHECK_DESTINATION = "Checking MIDI destination…", "MIDI 저장 위치 확인 중…";
    pub const WRITING = "Writing MIDI…", "MIDI 저장 중…";
    pub const REPLACE = "Replace MIDI file", "MIDI 파일 교체";
    pub const REPLACE_DETAIL =
        "Exporting replaces this file. The project and its source files stay unchanged.",
        "내보내면 이 파일을 교체합니다. 프로젝트와 원본 파일은 바뀌지 않습니다.";
    pub const EXPORT_STALE =
        "The project changed during export. Export again to use the current version.",
        "내보내는 중 프로젝트가 변경되었습니다. 현재 버전을 내보내려면 다시 시도하세요.";
    pub const COLLISION =
        "Choose a destination that is not a project, source or recovery file.",
        "프로젝트, 원본 또는 복구 파일이 아닌 위치를 선택하세요.";
    pub const TARGET_CHANGED =
        "The destination changed after it was checked. Export again and confirm the current file.",
        "확인 후 저장 위치의 파일이 변경되었습니다. 다시 내보내고 현재 파일을 확인하세요.";
    pub const NOT_MIDI =
        "The destination is not an existing MIDI file. Choose another name.",
        "저장 위치에 MIDI 파일이 아닌 항목이 있습니다. 다른 이름을 선택하세요.";
    pub const USE_TIMING = "Use file timing", "파일 템포·박자 사용";
    pub const TARGET_FILE_TIMING =
        "New instrument tracks at {bar}.{beat}.{pulse} · Use file timing: {bpm} BPM, {numerator}/{denominator}",
        "{bar}.{beat}.{pulse}에 새 악기 트랙 추가 · 파일 템포·박자 사용: {bpm} BPM, {numerator}/{denominator}";
    pub const TARGET_SONG_TIMING =
        "New instrument tracks at {bar}.{beat}.{pulse} · Keep song timing: {bpm} BPM, {numerator}/{denominator}",
        "{bar}.{beat}.{pulse}에 새 악기 트랙 추가 · 곡 템포·박자 유지: {bpm} BPM, {numerator}/{denominator}";
    pub const TIMING_ONLY =
        "No tracks to add · Use file timing: {bpm} BPM, {numerator}/{denominator}",
        "추가할 트랙 없음 · 파일 템포·박자 사용: {bpm} BPM, {numerator}/{denominator}";
    pub const TIMING_UNSELECTED =
        "No tracks to add. Select “Use file timing” to import.",
        "추가할 트랙이 없습니다. 가져오려면 ‘파일 템포·박자 사용’을 선택하세요.";
    pub const TIMING_COUNTS =
        "Tempo changes: {tempo_count} · Time signature changes: {meter_count} · Markers: {marker_count}",
        "템포 변화 {tempo_count}개 · 박자 변화 {meter_count}개 · 마커 {marker_count}개";
    pub const REPLACE_TIMING =
        "Replaces all song tempo, time signatures and markers. Tracks affected: {tracks}.",
        "곡의 템포·박자·마커를 모두 교체합니다. 영향을 받는 트랙 {tracks}개.";
    pub const REPLACE_AND_IMPORT = "Replace timing and import", "교체하고 가져오기";
    pub const TIMING_UNSUPPORTED =
        "File timing can’t be used: {reason}",
        "파일 템포·박자를 사용할 수 없습니다: {reason}";
    pub const TRACK_LIMIT =
        "This import would use {required} tracks; Foil supports {limit}. Remove tracks or import fewer files.",
        "가져오면 트랙이 {required}개가 됩니다. Foil은 최대 {limit}개를 지원합니다. 트랙을 삭제하거나 가져올 파일을 줄여 주세요.";
    pub const COUNTS =
        "Tracks: {track_count} · Notes: {note_count} · CCs: {cc_count}",
        "트랙 {track_count}개 · 노트 {note_count}개 · CC {cc_count}개";
    pub const SKIPPED_EVENTS =
        "Skipped · Metadata: {ignored_meta} · Program changes: {ignored_program} · Pitch bends: {ignored_pitch_bend} · SysEx: {ignored_sysex} · Other: {ignored_other}",
        "제외됨 · 메타데이터 {ignored_meta} · 프로그램 변경 {ignored_program} · 피치 벤드 {ignored_pitch_bend} · SysEx {ignored_sysex} · 기타 {ignored_other}";
    pub const REPAIRED_NOTES =
        "Unpaired note-offs skipped: {unmatched_off} · Notes closed at track end: {unclosed_on}",
        "짝이 없어 제외한 노트 종료 {unmatched_off}개 · 트랙 끝에서 닫은 노트 {unclosed_on}개";
    pub const WRONG_EXTENSION =
        "Choose a .mid or .midi file.",
        ".mid 또는 .midi 파일을 선택하세요.";
    pub const TOO_LARGE = "The MIDI file exceeds 64 MiB.", "MIDI 파일이 64 MiB를 초과합니다.";
    pub const UNSUPPORTED_FORMAT =
        "Choose a Standard MIDI File in format 0 or 1.",
        "형식 0 또는 1의 표준 MIDI 파일을 선택하세요.";
    pub const SMPTE_TIMING =
        "MIDI timing must use positive PPQ, not SMPTE.",
        "MIDI 타이밍은 SMPTE가 아닌 양수 PPQ여야 합니다.";
    pub const MALFORMED =
        "The MIDI file is invalid or incomplete.",
        "유효하지 않거나 불완전한 MIDI 파일입니다.";
    pub const TOO_MANY_TRACKS =
        "The file has too many MIDI tracks.",
        "파일의 MIDI 트랙이 너무 많습니다.";
    pub const NO_EVENTS =
        "There are no MIDI notes or controller events.",
        "MIDI 노트나 컨트롤러 이벤트가 없습니다.";
    pub const DELTA_TOO_LONG =
        "An event is too far from the previous event for a Standard MIDI File.",
        "이벤트 간격이 너무 길어 표준 MIDI 파일로 표현할 수 없습니다.";
    pub const UNSUPPORTED_TIMING =
        "MIDI can’t hold this song’s tempo curves or markers. Shorten long curves or move markers apart.",
        "이 곡의 템포 곡선이나 마커를 MIDI에 담을 수 없습니다. 긴 곡선을 줄이거나 마커 간격을 넓히세요.";
    pub const UNREPRESENTABLE_TEMPO =
        "The tempo cannot be represented.",
        "템포를 표현할 수 없습니다.";
    pub const CONFLICTING_TEMPO =
        "Different tempos share the same position.",
        "같은 위치에 서로 다른 템포가 있습니다.";
    pub const CONFLICTING_METER =
        "Different time signatures share the same position.",
        "같은 위치에 서로 다른 박자가 있습니다.";
    pub const CONFLICTING_MARKER =
        "Different markers share the same position.",
        "같은 위치에 서로 다른 마커가 있습니다.";
    pub const METER_POSITION =
        "A time signature changes in the middle of a bar.",
        "마디 중간에서 박자가 바뀝니다.";
    pub const UNSUPPORTED_METER =
        "The file uses an unsupported time signature.",
        "지원하지 않는 박자가 있습니다.";
    pub const MARKER_NAME =
        "A marker name is empty, too long or not valid text.",
        "비어 있거나 너무 길거나 올바른 텍스트가 아닌 마커 이름이 있습니다.";
    pub const TIMING_LIMIT =
        "The file has too many tempo changes, time signatures or markers.",
        "파일의 템포 변화, 박자 또는 마커가 너무 많습니다.";
    pub const CURVES_STEPPED =
        "Tempo curves become steps in MIDI",
        "MIDI에서는 템포 곡선이 계단식으로 변환됩니다";
    pub const NOTE_ORDER =
        "Overlapping notes end out of order on {track}, MIDI channel {channel}, pitch {pitch}, pulse {pulse}. Shorten or move one note.",
        "{track} 트랙의 MIDI 채널 {channel}, 음높이 {pitch}, 펄스 {pulse}에서 겹치는 노트의 종료 순서가 뒤바뀝니다. 노트를 줄이거나 옮겨 주세요.";
    pub const REPLACE_TITLE = "Replace “{name}”?", "‘{name}’ 파일을 교체할까요?";
    pub const EXPORTED = "Exported MIDI · {name}", "MIDI 내보냄 · {name}";
}

pub fn target(
    locale: Locale,
    adds_tracks: bool,
    file_timing: bool,
    map: &foil_project::time::TempoMap,
    at: u64,
) -> String {
    let position = map.position(at);
    let (bar, beat, pulse) = (position.bar(), position.beat(), position.offset());
    // Added tracks play the timing where they land; timing alone is named from the song start.
    let heard = if adds_tracks { at } else { 0 };
    let meter = map.meter_at(heard);
    let (numerator, denominator) = (meter.numerator(), meter.denominator());
    let bpm = map.bpm_at_pulse(heard);
    let rounded = format!("{bpm:.3}");
    let bpm = rounded.trim_end_matches('0').trim_end_matches('.');
    match (adds_tracks, file_timing) {
        (true, true) => sentence!(
            locale,
            TARGET_FILE_TIMING,
            bar,
            beat,
            pulse,
            bpm,
            numerator,
            denominator
        ),
        (true, false) => sentence!(
            locale,
            TARGET_SONG_TIMING,
            bar,
            beat,
            pulse,
            bpm,
            numerator,
            denominator
        ),
        (false, true) => sentence!(locale, TIMING_ONLY, bpm, numerator, denominator),
        (false, false) => TIMING_UNSELECTED.in_locale(locale).into(),
    }
}

pub fn timing_counts(
    locale: Locale,
    tempo_count: usize,
    meter_count: usize,
    marker_count: usize,
) -> String {
    sentence!(
        locale,
        TIMING_COUNTS,
        tempo_count,
        meter_count,
        marker_count
    )
}

pub fn replace_timing(locale: Locale, tracks: usize) -> String {
    sentence!(locale, REPLACE_TIMING, tracks)
}

pub fn track_limit(locale: Locale, required: usize, limit: usize) -> String {
    sentence!(locale, TRACK_LIMIT, required, limit)
}

pub fn counts(locale: Locale, summary: &MidiImportSummary) -> String {
    let MidiImportSummary {
        track_count,
        note_count,
        cc_count,
        ..
    } = summary;
    sentence!(locale, COUNTS, track_count, note_count, cc_count)
}

pub fn ignored(locale: Locale, summary: &MidiImportSummary) -> Option<String> {
    let MidiImportSummary {
        ignored_meta,
        ignored_program,
        ignored_pitch_bend,
        ignored_sysex,
        ignored_other,
        ..
    } = summary;
    (*ignored_meta + *ignored_program + *ignored_pitch_bend + *ignored_sysex + *ignored_other != 0)
        .then(|| {
            sentence!(
                locale,
                SKIPPED_EVENTS,
                ignored_meta,
                ignored_program,
                ignored_pitch_bend,
                ignored_sysex,
                ignored_other,
            )
        })
}

pub fn repaired(locale: Locale, summary: &MidiImportSummary) -> Option<String> {
    let MidiImportSummary {
        unmatched_off,
        unclosed_on,
        ..
    } = summary;
    (*unmatched_off + *unclosed_on != 0)
        .then(|| sentence!(locale, REPAIRED_NOTES, unmatched_off, unclosed_on))
}

pub fn file_error(
    locale: Locale,
    action: Message,
    path: &std::path::Path,
    error: &MidiFileError,
) -> String {
    let path = display_path(path);
    if let Some(detail) = error_detail(error) {
        return format!(
            "{} {}\n{path}",
            action.in_locale(locale),
            detail.in_locale(locale)
        );
    }
    match error {
        MidiFileError::NoteOrder {
            track,
            channel,
            pitch,
            pulse,
            ..
        } => {
            let cause = sentence!(locale, NOTE_ORDER, track, channel, pitch, pulse);
            format!("{} {cause}\n{path}", action.in_locale(locale))
        }
        _ => format!("{}\n{path}\n{error}", action.in_locale(locale)),
    }
}

/// Why a readable file's tempo, meters and markers can't replace the song's.
pub fn timing_error(locale: Locale, error: &MidiFileError) -> String {
    let reason = error_detail(error).map_or_else(
        || error.to_string(),
        |detail| detail.in_locale(locale).into(),
    );
    sentence!(locale, TIMING_UNSUPPORTED, reason)
}

fn error_detail(error: &MidiFileError) -> Option<Message> {
    Some(match error {
        MidiFileError::Extension => WRONG_EXTENSION,
        MidiFileError::TooLarge => TOO_LARGE,
        MidiFileError::Format => UNSUPPORTED_FORMAT,
        MidiFileError::Division => SMPTE_TIMING,
        MidiFileError::Malformed | MidiFileError::Parse(_) => MALFORMED,
        MidiFileError::Tracks => TOO_MANY_TRACKS,
        MidiFileError::Empty => NO_EVENTS,
        MidiFileError::Delta => DELTA_TOO_LONG,
        MidiFileError::Tempo => UNREPRESENTABLE_TEMPO,
        MidiFileError::Timing => UNSUPPORTED_TIMING,
        MidiFileError::ConflictingTempo => CONFLICTING_TEMPO,
        MidiFileError::ConflictingTimeSignature => CONFLICTING_METER,
        MidiFileError::ConflictingMarker => CONFLICTING_MARKER,
        MidiFileError::TimeSignaturePosition => METER_POSITION,
        MidiFileError::UnsupportedTimeSignature => UNSUPPORTED_METER,
        MidiFileError::MarkerName => MARKER_NAME,
        MidiFileError::TimingLimit => TIMING_LIMIT,
        _ => return None,
    })
}

pub fn replace_title(locale: Locale, path: &std::path::Path) -> String {
    let name = super::import::file_name(path);
    sentence!(locale, REPLACE_TITLE, name)
}

pub fn exported(locale: Locale, path: &std::path::Path, stepped: bool) -> String {
    let name = super::import::file_name(path);
    let exported = sentence!(locale, EXPORTED, name);
    if stepped {
        format!("{exported} · {}", CURVES_STEPPED.in_locale(locale))
    } else {
        exported
    }
}

#[cfg(test)]
mod tests {
    use foil_project::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};

    use super::*;

    #[test]
    fn tempo_map_review_target_names_the_timing_where_tracks_land() {
        let point = |pulse, bpm| {
            TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold)
        };
        let map = TempoMap::new(
            vec![point(0, 120.), point(3840, 90.)],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(2, 3, 4).unwrap(),
            ],
        )
        .unwrap();
        for file_timing in [false, true] {
            let tracks = target(Locale::En, true, file_timing, &map, 3840);
            assert!(tracks.ends_with("90 BPM, 3/4"), "{tracks}");
        }
        let timing_only = target(Locale::En, false, true, &map, 3840);
        assert!(timing_only.ends_with("120 BPM, 4/4"), "{timing_only}");
    }
}
