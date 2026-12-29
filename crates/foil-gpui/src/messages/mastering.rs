use super::catalog;

catalog! { "mastering":
    pub(crate) const MASTERING = "Mastering", "마스터링";
    pub(crate) const APPLY = "Apply mastering", "마스터링 적용";
    pub(crate) const INTRO =
        "Processes the mix after Master, in playback and WAV export. Stems stay as they are.",
        "Master 다음에서 믹스를 처리합니다. 재생과 WAV 내보내기에 적용되고 스템은 그대로입니다.";
    pub(crate) const CHAIN = "Chain", "체인";
    pub(crate) const ALWAYS_LAST = "Always last", "항상 마지막";
    pub(crate) const LOUDNESS = "Loudness", "음량";
    pub(crate) const CEILING = "Ceiling", "피크 상한";
    pub(crate) const MATCH = "Match target", "목표에 맞추기";
    pub(crate) const MATCHING = "Matching… {percent}%", "맞추는 중… {percent}%";
    pub(crate) const RESULT =
        "{loudness} LUFS · {peak} dBTP · limiter down to {reduction} dB",
        "{loudness} LUFS · {peak} dBTP · 리미터 최대 {reduction} dB";
    pub(crate) const SHORTFALL =
        "{distance} LU below the target, as far as the limiter goes under this ceiling. Raise the mix, add a compressor or lower the target.",
        "목표보다 {distance} LU 작습니다. 이 피크 상한에서 리미터로 올릴 수 있는 만큼 올렸습니다. 믹스를 키우거나, 컴프레서를 넣거나, 목표를 낮추세요.";
    pub(crate) const OFF_TARGET_LOW = "{distance} LU below the target", "목표보다 {distance} LU 작음";
    pub(crate) const OFF_TARGET_HIGH = "{distance} LU above the target", "목표보다 {distance} LU 큼";
    pub(crate) const STALE = "The song has changed. Match again.", "곡이 바뀌었습니다. 다시 맞추세요.";
    pub(crate) const CHANGED = "The song changed meanwhile, so nothing was applied.", "그사이 곡이 바뀌어 적용하지 않았습니다.";
    pub(crate) const UNMEASURABLE = "The song is too quiet or too short to measure.", "곡이 너무 작거나 짧아 잴 수 없습니다.";
    pub(crate) const PEAK_CEILING =
        "No measured gain kept the true peak under the ceiling. Turn down the mix or use High Quality.",
        "측정한 게인으로는 트루 피크를 상한 이하로 유지할 수 없습니다. 믹스 음량을 낮추거나 고품질 모드를 사용하세요.";
    pub(crate) const NEEDS_ON = "Turn on mastering first.", "먼저 마스터링을 켜세요.";
    pub(crate) const STRIP_ON = "Mastering is on. Open the panel.", "마스터링이 켜져 있습니다. 패널을 엽니다.";
    pub(crate) const STRIP_OFF = "Mastering is off. Open the panel.", "마스터링이 꺼져 있습니다. 패널을 엽니다.";
    pub(crate) const TARGET = "Target", "목표";
    pub(crate) const BEFORE_AFTER = "Before and after", "전후 비교";
    pub(crate) const A_BEFORE = "A Before", "A 적용 전";
    pub(crate) const B_AFTER = "B After", "B 적용 후";
    pub(crate) const INCLUDE = "Include mastering", "마스터링 포함";
    pub(crate) const STEMS_DRY = "Stems do not include mastering.", "스템에는 마스터링이 들어가지 않습니다.";
    pub(crate) const TURNED_ON = "Turn on mastering", "마스터링 켜기";
    pub(crate) const TURNED_OFF = "Turn off mastering", "마스터링 끄기";
    pub(crate) const TARGET_EDIT = "Mastering target · {value} LUFS", "마스터링 목표 · {value} LUFS";
}
