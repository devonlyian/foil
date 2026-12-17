use super::{Locale, Message, sentence};

use std::{ops::Range, time::Duration};

use foil_project::time::{TICKS_PER_SECOND, Time};

use super::transport::elapsed_time;

pub(crate) const SHOW: Message = Message::new("Show takes", "테이크 보기");
pub(crate) const CLIP: Message = Message::new("Clip", "클립");
pub(crate) const TAKES: Message = Message::new("Takes", "테이크");
pub(crate) const COMP: Message = Message::new("Active comp", "활성 컴프");
pub(crate) const EMPTY_COMP: Message = Message::new("No active clips", "활성 클립 없음");
pub(crate) const ORIGINALS: Message = Message::new("Preserved originals", "보존된 원본");
pub(crate) const ORIGINAL: Message = Message::new("Original", "원본");
pub(crate) const ACTIVE: Message = Message::new("Active", "활성");
pub(crate) const MISSING: Message = Message::new("Missing", "누락됨");
pub(crate) const WHOLE: Message = Message::new("Use whole take", "전체 테이크 사용");
pub(crate) const LINK: Message = Message::new("Link tracks…", "트랙 연결…");
pub(crate) const LINK_TITLE: Message = Message::new("Link tracks", "트랙 연결");
pub(crate) const LINK_HELP: Message = Message::new("Match by lane position", "레인 순서로 맞추기");
pub(crate) const LINK_SCOPE: Message = Message::new(
    "Select at least one other track. Takes are matched by number, not by recording time.",
    "선택한 트랙에서 같은 레인 위치의 테이크를 사용합니다.",
);
pub(crate) const UNLINK: Message = Message::new("Unlink", "연결 해제");
pub(crate) const UNLINKED: Message = Message::new(
    "Tracks unlinked because a member was removed.",
    "멤버 트랙이 제거되어 연결을 해제했습니다.",
);
pub(crate) const SWIPE: Message = Message::new(
    "Swipe a take, or extend a range with Shift + arrow and press Enter.",
    "범위를 드래그하거나 키보드로 선택해 이 테이크를 사용하세요.",
);

pub(crate) fn name(locale: Locale, ordinal: Option<usize>) -> String {
    ordinal.map_or_else(
        || ORIGINAL.in_locale(locale).into(),
        |ordinal| sentence!(locale, "Take {ordinal}", "테이크 {ordinal}"),
    )
}

pub(crate) fn duration(time: Time) -> String {
    elapsed_time(Duration::from_millis(
        time.ticks() / (TICKS_PER_SECOND / 1000),
    ))
}

pub(crate) fn target(track: &str, take: &str, time: Range<Time>) -> String {
    format!(
        "{track} · {take} · {} – {}",
        duration(time.start),
        duration(time.end)
    )
}

pub(crate) fn linked_tracks(locale: Locale, count: usize, names: &str) -> String {
    sentence!(
        locale,
        "{count} linked tracks: {names}",
        "연결된 트랙 {count}개: {names}"
    )
}
