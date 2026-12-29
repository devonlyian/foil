use super::catalog;

catalog! { "mastering":
    pub(crate) const MASTERING = "Mastering", "마스터링";
    pub(crate) const APPLY = "Apply mastering", "마스터링 적용";
    pub(crate) const TARGET = "Target", "목표";
    pub(crate) const TURNED_ON = "Turn on mastering", "마스터링 켜기";
    pub(crate) const TURNED_OFF = "Turn off mastering", "마스터링 끄기";
    pub(crate) const TARGET_EDIT = "Mastering target · {value} LUFS", "마스터링 목표 · {value} LUFS";
}
