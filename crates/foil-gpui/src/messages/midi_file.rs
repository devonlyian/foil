use foil_project::session::midi::smf::{MidiFileError, MidiImportSummary};

use super::{Locale, Message, sentence};

pub const IMPORT_MENU: Message = Message::new("Import MIDI…", "MIDI 가져오기…");
pub const EXPORT_MENU: Message = Message::new("Export MIDI…", "MIDI 내보내기…");
pub const IMPORT_PICKER: Message = Message::new("Choose MIDI files", "MIDI 파일 선택");
pub const IMPORT_TITLE: Message = Message::new("Import MIDI", "MIDI 가져오기");
pub const CHECKING: Message = Message::new("Reading MIDI…", "MIDI 읽는 중…");
pub const MIXED_DROP: Message = Message::new(
    "Drop audio and MIDI files separately.",
    "오디오와 MIDI 파일을 따로 놓아 주세요.",
);
pub const TEMPO_LIMIT: Message = Message::new(
    "The file’s first tempo is outside the project’s supported range.",
    "파일의 첫 템포가 프로젝트에서 지원하는 범위를 벗어납니다.",
);
pub const FILENAME: Message = Message::new("MIDI file", "MIDI 파일");
pub const IMPORT_FAILED: Message =
    Message::new("Couldn’t import MIDI.", "MIDI를 가져올 수 없습니다.");
pub const EXPORT_FAILED: Message =
    Message::new("Couldn’t export MIDI.", "MIDI를 내보낼 수 없습니다.");
pub const CHECK_DESTINATION: Message =
    Message::new("Checking MIDI destination…", "MIDI 저장 위치 확인 중…");
pub const WRITING: Message = Message::new("Writing MIDI…", "MIDI 저장 중…");
pub const REPLACE: Message = Message::new("Replace MIDI file", "MIDI 파일 교체");
pub const REPLACE_DETAIL: Message = Message::new(
    "Exporting replaces this file. The project and its source files stay unchanged.",
    "내보내면 이 파일을 교체합니다. 프로젝트와 원본 파일은 바뀌지 않습니다.",
);
pub const EXPORT_STALE: Message = Message::new(
    "The project changed during export. Export again to use the current version.",
    "내보내는 중 프로젝트가 변경되었습니다. 현재 버전을 내보내려면 다시 시도하세요.",
);
pub const COLLISION: Message = Message::new(
    "Choose a destination that is not a project, source or recovery file.",
    "프로젝트, 원본 또는 복구 파일이 아닌 위치를 선택하세요.",
);
pub const TARGET_CHANGED: Message = Message::new(
    "The destination changed after it was checked. Export again and confirm the current file.",
    "확인 후 저장 위치의 파일이 변경되었습니다. 다시 내보내고 현재 파일을 확인하세요.",
);
pub const NOT_MIDI: Message = Message::new(
    "The destination is not an existing MIDI file. Choose another name.",
    "저장 위치에 MIDI 파일이 아닌 항목이 있습니다. 다른 이름을 선택하세요.",
);

pub fn target(
    locale: Locale,
    bar: u64,
    beat: u64,
    pulse: u64,
    bpm: u16,
    adopts_tempo: bool,
) -> String {
    if adopts_tempo {
        sentence!(
            locale,
            "New instrument tracks at {bar}.{beat}.{pulse} · Set project tempo to {bpm} BPM · 4/4",
            "{bar}.{beat}.{pulse}에 새 악기 트랙 추가 · 프로젝트 템포 {bpm} BPM으로 설정 · 4/4"
        )
    } else {
        sentence!(
            locale,
            "New instrument tracks at {bar}.{beat}.{pulse} · Keep {bpm} BPM and 4/4",
            "{bar}.{beat}.{pulse}에 새 악기 트랙 추가 · {bpm} BPM 및 4/4 유지"
        )
    }
}

pub fn track_limit(locale: Locale, required: usize, limit: usize) -> String {
    sentence!(
        locale,
        "This import would use {required} tracks; Foil supports {limit}. Remove tracks or import fewer files.",
        "가져오면 트랙이 {required}개가 됩니다. Foil은 최대 {limit}개를 지원합니다. 트랙을 삭제하거나 가져올 파일을 줄여 주세요."
    )
}

pub fn counts(locale: Locale, summary: &MidiImportSummary) -> String {
    let MidiImportSummary {
        track_count,
        note_count,
        cc_count,
        ..
    } = summary;
    sentence!(
        locale,
        "Tracks: {track_count} · Notes: {note_count} · CCs: {cc_count}",
        "트랙 {track_count}개 · 노트 {note_count}개 · CC {cc_count}개"
    )
}

pub fn file_tempo(locale: Locale, bpm: Option<u32>) -> String {
    match bpm {
        Some(bpm) => sentence!(
            locale,
            "First tempo: {bpm} BPM (rounded)",
            "첫 템포: {bpm} BPM(반올림)"
        ),
        None => sentence!(locale, "No tempo specified", "템포 지정 없음"),
    }
}

pub fn file_meter(locale: Locale, meter: Option<(u8, u8)>) -> String {
    match meter {
        Some((numerator, exponent)) if exponent < 32 => {
            let denominator = 1u32 << exponent;
            sentence!(
                locale,
                "First meter: {numerator}/{denominator}",
                "첫 박자: {numerator}/{denominator}"
            )
        }
        Some((numerator, exponent)) => sentence!(
            locale,
            "First meter: {numerator}/2^{exponent}",
            "첫 박자: {numerator}/2^{exponent}"
        ),
        None => sentence!(locale, "No meter specified", "박자 지정 없음"),
    }
}

pub const RELATIVE_ONLY: Message = Message::new(
    "Foil keeps relative beat positions, not tempo or meter changes.",
    "Foil은 상대 박 위치만 유지하며 템포와 박자 변화는 가져오지 않습니다.",
);

pub fn ignored(locale: Locale, summary: &MidiImportSummary) -> Option<String> {
    let MidiImportSummary {
        ignored_meta,
        ignored_program,
        ignored_pitch_bend,
        ignored_sysex,
        ignored_other,
        ..
    } = summary;
    (*ignored_meta + *ignored_program + *ignored_pitch_bend + *ignored_sysex + *ignored_other != 0).then(|| sentence!(locale,
        "Skipped · Metadata: {ignored_meta} · Program changes: {ignored_program} · Pitch bends: {ignored_pitch_bend} · SysEx: {ignored_sysex} · Other: {ignored_other}",
        "제외됨 · 메타데이터 {ignored_meta} · 프로그램 변경 {ignored_program} · 피치 벤드 {ignored_pitch_bend} · SysEx {ignored_sysex} · 기타 {ignored_other}"
    ))
}

pub fn repaired(locale: Locale, summary: &MidiImportSummary) -> Option<String> {
    let MidiImportSummary {
        unmatched_off,
        unclosed_on,
        ..
    } = summary;
    (*unmatched_off + *unclosed_on != 0).then(|| sentence!(locale,
        "Unpaired note-offs skipped: {unmatched_off} · Notes closed at track end: {unclosed_on}",
        "짝이 없어 제외한 노트 종료 {unmatched_off}개 · 트랙 끝에서 닫은 노트 {unclosed_on}개"
    ))
}

pub fn file_error(
    locale: Locale,
    action: Message,
    path: &std::path::Path,
    error: &MidiFileError,
) -> String {
    let detail = match error {
        MidiFileError::Extension => Message::new(
            "Choose a .mid or .midi file.",
            ".mid 또는 .midi 파일을 선택하세요.",
        ),
        MidiFileError::TooLarge => Message::new(
            "The MIDI file exceeds 64 MiB.",
            "MIDI 파일이 64 MiB를 초과합니다.",
        ),
        MidiFileError::Format => Message::new(
            "Choose a Standard MIDI File in format 0 or 1.",
            "형식 0 또는 1의 표준 MIDI 파일을 선택하세요.",
        ),
        MidiFileError::Division => Message::new(
            "MIDI timing must use positive PPQ, not SMPTE.",
            "MIDI 타이밍은 SMPTE가 아닌 양수 PPQ여야 합니다.",
        ),
        MidiFileError::Malformed | MidiFileError::Parse(_) => Message::new(
            "The MIDI file is invalid or incomplete.",
            "유효하지 않거나 불완전한 MIDI 파일입니다.",
        ),
        MidiFileError::Tracks => Message::new(
            "The file has too many MIDI tracks.",
            "파일의 MIDI 트랙이 너무 많습니다.",
        ),
        MidiFileError::Empty => Message::new(
            "There are no MIDI notes or controller events.",
            "MIDI 노트나 컨트롤러 이벤트가 없습니다.",
        ),
        MidiFileError::Delta => Message::new(
            "An event is too far from the previous event for a Standard MIDI File.",
            "이벤트 간격이 너무 길어 표준 MIDI 파일로 표현할 수 없습니다.",
        ),
        MidiFileError::Tempo => Message::new(
            "The tempo cannot be represented.",
            "템포를 표현할 수 없습니다.",
        ),
        MidiFileError::NoteOrder {
            track,
            channel,
            pitch,
            pulse,
            ..
        } => {
            let cause = sentence!(
                locale,
                "Overlapping notes end out of order on {track}, MIDI channel {channel}, pitch {pitch}, pulse {pulse}. Shorten or move one note.",
                "{track} 트랙의 MIDI 채널 {channel}, 음높이 {pitch}, 펄스 {pulse}에서 겹치는 노트의 종료 순서가 뒤바뀝니다. 노트를 줄이거나 옮겨 주세요."
            );
            return format!("{} {cause}\n{}", action.in_locale(locale), path.display());
        }
        MidiFileError::Io(error) => {
            return format!("{}\n{}\n{error}", action.in_locale(locale), path.display());
        }
        _ => return format!("{}\n{}\n{error}", action.in_locale(locale), path.display()),
    };
    format!(
        "{} {}\n{}",
        action.in_locale(locale),
        detail.in_locale(locale),
        path.display()
    )
}

pub fn replace_title(locale: Locale, path: &std::path::Path) -> String {
    let name = super::import::file_name(path);
    sentence!(locale, "Replace “{name}”?", "‘{name}’ 파일을 교체할까요?")
}

pub fn exported(locale: Locale, path: &std::path::Path) -> String {
    let name = super::import::file_name(path);
    sentence!(locale, "Exported MIDI · {name}", "MIDI 내보냄 · {name}")
}
