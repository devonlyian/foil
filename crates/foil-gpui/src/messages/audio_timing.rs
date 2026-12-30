use super::catalog;

catalog! { "audio_timing":
    pub(crate) const TRACK_TEMPO = "Track tempo", "트랙 템포";
    pub(crate) const FIXED = "Don’t follow", "고정";
    pub(crate) const FOLLOW = "Follow", "시작만 따라가기";
    pub(crate) const STRETCH = "Timestretch", "길이도 맞추기";
    pub(crate) const STRETCH_NEW = "Stretch audio files to song tempo", "새 트랙의 오디오를 곡 템포에 맞추기";
    pub(crate) const FILE_TEMPO_MENU = "File tempo…", "파일 템포…";
    pub(crate) const SPEED_MENU = "Speedup…", "재생 속도…";
    pub(crate) const FILE_TEMPO = "File tempo", "파일 템포";
    pub(crate) const SPEED = "Speedup", "재생 속도";
    pub(crate) const BPM = "BPM", "BPM";
    pub(crate) const FACTOR = "Factor (0.125–8)", "배율 (0.125–8)";
    pub(crate) const UNKNOWN = "Unknown", "알 수 없음";
    pub(crate) const VARIES = "Detected, varies", "감지됨, 가변";
    pub(crate) const RECORDED = "Recorded with the song tempo", "녹음 당시 곡 템포";
    pub(crate) const NO_FILE_TEMPO = "No file tempo — only the start follows", "파일 템포가 없어 시작 위치만 따라갑니다";
    pub(crate) const REPLACES_VARIATION = "A constant tempo replaces the file’s tempo changes.", "고정 템포가 파일의 템포 변화 정보를 대체합니다.";
    pub(crate) const IMPACT = "Affects {clips} clips and {takes} takes on: {tracks}", "영향: 클립 {clips}개, 테이크 {takes}개 · 트랙: {tracks}";
    pub(crate) const HIDDEN = "Also used by frozen originals on: {tracks}", "프리즈된 원본에도 쓰입니다: {tracks}";
    pub(crate) const SPEED_IMPACT = "Changes only this clip: {clip}", "이 클립만 바뀝니다: {clip}";
    pub(crate) const FROM_NAME = "{bpm} BPM from the file name", "파일 이름의 {bpm} BPM";
    pub(crate) const FROM_LENGTH = "{bpm} BPM if {bars} bars", "{bars}마디라면 {bpm} BPM";
    pub(crate) const HALF = "½×", "½×";
    pub(crate) const DOUBLE = "2×", "2×";
    pub(crate) const CLEAR = "Clear file tempo", "파일 템포 지우기";
    pub(crate) const INVALID_BPM = "Enter 1–65535 BPM with up to three decimals.", "1–65535 BPM을 소수 셋째 자리까지 입력하세요.";
    pub(crate) const INVALID_SPEED = "Enter a factor from 0.125 to 8.", "0.125에서 8 사이의 배율을 입력하세요.";
    pub(crate) const APPLY = "Apply", "적용";
    pub(crate) const CANCEL = "Cancel", "취소";
}
