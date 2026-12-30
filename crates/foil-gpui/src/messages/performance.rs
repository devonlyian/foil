use super::catalog;

catalog! { "performance":
    pub(crate) const DETECT_MENU = "Detect tempo…", "템포 감지…";
    pub(crate) const EXTRACT_MENU = "Extract to tempo track…", "템포 트랙으로 추출…";
    pub(crate) const FIT_BAR_MENU = "Fit bar to time…", "마디를 시간에 맞추기…";
    pub(crate) const FIT_CLIP_MENU = "Fit clip to time…", "클립을 시간에 맞추기…";
    pub(crate) const DEFINE_TEMPO_MENU = "Define file tempo…", "파일 템포 정의…";
}
