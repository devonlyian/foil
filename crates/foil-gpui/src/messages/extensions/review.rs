//! Copy for reviewing a tool's proposal. Consent and provenance, so packs can't replace it.

use super::super::{Locale, Message, sentence};

pub(crate) const READY: Message =
    Message::new("Extension proposal ready", "확장 제안이 준비됐습니다");
pub(crate) const REVIEW_BUSY: Message = Message::new(
    "Finish the current review first.",
    "진행 중인 검토를 먼저 마치세요.",
);
pub(crate) const SHOW_COMPARISON: Message = Message::new("Show comparison", "비교 보기");
pub(crate) const APPLY_ALL: Message = Message::new("Apply all", "모두 적용");
pub(crate) const DISCARD: Message = Message::new("Discard", "폐기");
pub(crate) const APPLIED: Message = Message::new("Applied.", "적용했습니다.");
pub(crate) const SONG_CHANGED: Message = Message::new(
    "Song changed. Run again.",
    "곡이 바뀌었습니다. 다시 실행하세요.",
);
pub(crate) const APPLY_FAILED: Message = Message::new(
    "Couldn’t apply. Nothing was changed.",
    "적용하지 못했습니다. 곡은 그대로입니다.",
);
pub(crate) const RECORDING: Message = Message::new(
    "Stop recording before applying.",
    "녹음을 멈춘 뒤 적용하세요.",
);
pub(crate) const WAIT_DOCUMENT: Message = Message::new(
    "Wait for the project change to finish.",
    "프로젝트 변경이 끝날 때까지 기다리세요.",
);
pub(crate) const TARGET_EXCLUDED: Message = Message::new(
    "A target track is muted or excluded by solo. Restore its audio path.",
    "대상 트랙이 음소거되었거나 솔로에서 제외되었습니다. 오디오 경로를 복원하세요.",
);
pub(crate) const HEAR_B: Message = Message::new(
    "Listen to B before applying.",
    "적용하기 전에 B를 들어 보세요.",
);

pub(crate) fn source(locale: Locale, key: &str, version: &str, source: &str) -> String {
    sentence!(
        locale,
        "{key} · version {version} · {source}",
        "{key} · 버전 {version} · {source}",
    )
}

pub(crate) fn target(locale: Locale, track: &str, first: u64, last: u64, notes: usize) -> String {
    if first == last {
        sentence!(
            locale,
            "{track} · bar {first} · notes: {notes}",
            "{track} · {first}마디 · 노트 {notes}개",
        )
    } else {
        sentence!(
            locale,
            "{track} · bars {first}–{last} · notes: {notes}",
            "{track} · {first}–{last}마디 · 노트 {notes}개",
        )
    }
}

/// The history entry of an approved tool proposal.
pub(crate) fn applied(locale: Locale, command: &str) -> String {
    sentence!(locale, "Extension · {command}", "확장 · {command}")
}
