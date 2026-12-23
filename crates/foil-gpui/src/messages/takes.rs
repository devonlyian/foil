use super::{Locale, catalog, sentence};

use std::{ops::Range, time::Duration};

use foil_project::time::{TICKS_PER_SECOND, Time};

use super::transport::elapsed_time;

catalog! { "takes":
    pub(crate) const SHOW = "Show takes", "테이크 보기";
    pub(crate) const CLIP = "Clip", "클립";
    pub(crate) const TAKES = "Takes", "테이크";
    pub(crate) const COMP = "Active comp", "활성 컴프";
    pub(crate) const EMPTY_COMP = "No active clips", "활성 클립 없음";
    pub(crate) const ORIGINALS = "Preserved originals", "보존된 원본";
    pub(crate) const ORIGINAL = "Original", "원본";
    pub(crate) const ACTIVE = "Active", "활성";
    pub(crate) const MISSING = "Missing", "누락됨";
    pub(crate) const WHOLE = "Use whole take", "전체 테이크 사용";
    pub(crate) const LINK = "Link tracks…", "트랙 연결…";
    pub(crate) const LINK_TITLE = "Link tracks", "트랙 연결";
    pub(crate) const LINK_HELP = "Match by lane position", "레인 순서로 맞추기";
    pub(crate) const LINK_SCOPE =
        "Select at least one other track. Takes are matched by number, not by recording time.",
        "선택한 트랙에서 같은 레인 위치의 테이크를 사용합니다.";
    pub(crate) const UNLINK = "Unlink", "연결 해제";
    pub(crate) const UNLINKED =
        "Tracks unlinked because a member was removed.",
        "멤버 트랙이 제거되어 연결을 해제했습니다.";
    pub(crate) const SWIPE =
        "Swipe a take, or extend a range with Shift + arrow and press Enter.",
        "범위를 드래그하거나 키보드로 선택해 이 테이크를 사용하세요.";
    const TAKE = "Take {ordinal}", "테이크 {ordinal}";
    const LINKED_TRACKS = "{count} linked tracks: {names}", "연결된 트랙 {count}개: {names}";
}

pub(crate) fn name(locale: Locale, ordinal: Option<usize>) -> String {
    ordinal.map_or_else(
        || ORIGINAL.in_locale(locale).into(),
        |ordinal| sentence!(locale, TAKE, ordinal),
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
    sentence!(locale, LINKED_TRACKS, count, names)
}
