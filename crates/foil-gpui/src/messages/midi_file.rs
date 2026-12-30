use foil_project::session::midi::smf::{MidiFileError, MidiImportSummary};

use super::{Locale, Message, catalog, display_path, sentence};

catalog! { "midi_file":
    pub const IMPORT_MENU = "Import MIDI…", "MIDI 가져오기…";
    pub const EXPORT_MENU = "Export MIDI…", "MIDI 내보내기…";
    pub const IMPORT_PICKER = "Choose MIDI files", "MIDI 파일 선택";
    pub const IMPORT_TITLE = "Import MIDI", "MIDI 가져오기";
    pub const CHECKING = "Reading MIDI…", "MIDI 읽는 중…";
    pub const MIXED_DROP = "Drop audio and MIDI files separately.", "오디오와 MIDI 파일을 따로 놓아 주세요.";
    pub const TEMPO_LIMIT =
        "The file’s first tempo is outside the project’s supported range.",
        "파일의 첫 템포가 프로젝트에서 지원하는 범위를 벗어납니다.";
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
    pub const RELATIVE_ONLY =
        "Foil keeps relative beat positions, not tempo or meter changes.",
        "Foil은 상대 박 위치만 유지하며 템포와 박자 변화는 가져오지 않습니다.";
    pub const TARGET_ADOPT_TEMPO =
        "New instrument tracks at {bar}.{beat}.{pulse} · Set project tempo to {bpm} BPM · 4/4",
        "{bar}.{beat}.{pulse}에 새 악기 트랙 추가 · 프로젝트 템포 {bpm} BPM으로 설정 · 4/4";
    pub const TARGET_KEEP_TEMPO =
        "New instrument tracks at {bar}.{beat}.{pulse} · Keep {bpm} BPM and 4/4",
        "{bar}.{beat}.{pulse}에 새 악기 트랙 추가 · {bpm} BPM 및 4/4 유지";
    pub const TRACK_LIMIT =
        "This import would use {required} tracks; Foil supports {limit}. Remove tracks or import fewer files.",
        "가져오면 트랙이 {required}개가 됩니다. Foil은 최대 {limit}개를 지원합니다. 트랙을 삭제하거나 가져올 파일을 줄여 주세요.";
    pub const COUNTS =
        "Tracks: {track_count} · Notes: {note_count} · CCs: {cc_count}",
        "트랙 {track_count}개 · 노트 {note_count}개 · CC {cc_count}개";
    pub const FIRST_TEMPO = "First tempo: {bpm} BPM (rounded)", "첫 템포: {bpm} BPM(반올림)";
    pub const NO_TEMPO = "No tempo specified", "템포 지정 없음";
    pub const FIRST_METER =
        "First meter: {numerator}/{denominator}",
        "첫 박자: {numerator}/{denominator}";
    pub const FIRST_METER_POWER =
        "First meter: {numerator}/2^{exponent}",
        "첫 박자: {numerator}/2^{exponent}";
    pub const NO_METER = "No meter specified", "박자 지정 없음";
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
        "MIDI cannot represent this song’s timing without changes.",
        "이 곡의 템포와 박자를 MIDI에 그대로 저장할 수 없습니다.";
    pub const UNREPRESENTABLE_TEMPO =
        "The tempo cannot be represented.",
        "템포를 표현할 수 없습니다.";
    pub const NOTE_ORDER =
        "Overlapping notes end out of order on {track}, MIDI channel {channel}, pitch {pitch}, pulse {pulse}. Shorten or move one note.",
        "{track} 트랙의 MIDI 채널 {channel}, 음높이 {pitch}, 펄스 {pulse}에서 겹치는 노트의 종료 순서가 뒤바뀝니다. 노트를 줄이거나 옮겨 주세요.";
    pub const REPLACE_TITLE = "Replace “{name}”?", "‘{name}’ 파일을 교체할까요?";
    pub const EXPORTED = "Exported MIDI · {name}", "MIDI 내보냄 · {name}";
}

pub fn target(
    locale: Locale,
    bar: u64,
    beat: u64,
    pulse: u64,
    bpm: u16,
    adopts_tempo: bool,
) -> String {
    if adopts_tempo {
        sentence!(locale, TARGET_ADOPT_TEMPO, bar, beat, pulse, bpm)
    } else {
        sentence!(locale, TARGET_KEEP_TEMPO, bar, beat, pulse, bpm)
    }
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

pub fn file_tempo(locale: Locale, bpm: Option<u32>) -> String {
    match bpm {
        Some(bpm) => sentence!(locale, FIRST_TEMPO, bpm),
        None => NO_TEMPO.in_locale(locale).into(),
    }
}

pub fn file_meter(locale: Locale, meter: Option<(u8, u8)>) -> String {
    match meter {
        Some((numerator, exponent)) if exponent < 32 => {
            let denominator = 1u32 << exponent;
            sentence!(locale, FIRST_METER, numerator, denominator)
        }
        Some((numerator, exponent)) => sentence!(locale, FIRST_METER_POWER, numerator, exponent),
        None => NO_METER.in_locale(locale).into(),
    }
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
    let detail = match error {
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
        MidiFileError::NoteOrder {
            track,
            channel,
            pitch,
            pulse,
            ..
        } => {
            let cause = sentence!(locale, NOTE_ORDER, track, channel, pitch, pulse);
            return format!("{} {cause}\n{path}", action.in_locale(locale));
        }
        MidiFileError::Io(error) => {
            return format!("{}\n{path}\n{error}", action.in_locale(locale));
        }
        _ => return format!("{}\n{path}\n{error}", action.in_locale(locale)),
    };
    format!(
        "{} {}\n{path}",
        action.in_locale(locale),
        detail.in_locale(locale)
    )
}

pub fn replace_title(locale: Locale, path: &std::path::Path) -> String {
    let name = super::import::file_name(path);
    sentence!(locale, REPLACE_TITLE, name)
}

pub fn exported(locale: Locale, path: &std::path::Path) -> String {
    let name = super::import::file_name(path);
    sentence!(locale, EXPORTED, name)
}
