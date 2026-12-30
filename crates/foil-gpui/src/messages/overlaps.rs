use super::catalog;

catalog! { "overlaps":
    pub(crate) const NO_OVERLAP = "No overlap when editing", "편집할 때 겹치지 않게 배치";
    pub(crate) const OVERLAPPING = "Overlapping clips", "겹친 클립";
    pub(crate) const PLAY_OVERLAPS = "Play overlaps", "겹친 오디오 함께 재생";
    pub(crate) const COVERED_CLIP = "Covers another clip", "다른 클립을 가림";
}
