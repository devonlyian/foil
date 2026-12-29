//! Copy of freezing and bouncing.

use foil_project::session::print::Tail;

use super::{Locale, catalog, sentence};

catalog! { "print":
    pub(crate) const FREEZE_MENU = "Freeze…", "프리즈…";
    pub(crate) const UNFREEZE_MENU = "Unfreeze…", "프리즈 해제…";
    pub(crate) const BOUNCE_MENU = "Bounce to New Track…", "새 트랙으로 바운스…";
    pub(crate) const BOUNCE_SELECTION = "Bounce selection", "선택 바운스";
    pub(crate) const MUTE_PARTS = "Mute parts", "파트 음소거";
    pub(crate) const UNMUTE_PARTS = "Unmute parts", "파트 음소거 해제";
    pub(crate) const MUTED = "Muted", "음소거됨";
    pub(crate) const FREEZE_TITLE = "Freeze tracks", "트랙 프리즈";
    pub(crate) const UNFREEZE_TITLE = "Unfreeze tracks", "트랙 프리즈 해제";
    pub(crate) const BOUNCE_TITLE = "Bounce to new tracks", "새 트랙으로 바운스";
    pub(crate) const FREEZE = "Freeze", "프리즈";
    pub(crate) const UNFREEZE = "Unfreeze", "프리즈 해제";
    pub(crate) const BOUNCE = "Bounce", "바운스";
    pub(crate) const FREEZE_HINT =
        "Plays rendered audio while the instrument and inserts rest. Volume, pan, sends and output stay adjustable.",
        "렌더링한 오디오로 재생하고 악기와 인서트를 쉬게 합니다. 볼륨, 팬, 센드, 출력은 계속 조절할 수 있습니다.";
    pub(crate) const UNFREEZE_HINT =
        "Brings back the clips, instrument and inserts from before the freeze.",
        "프리즈하기 전의 클립, 악기, 인서트를 되돌립니다.";
    pub(crate) const BOUNCE_HINT = "The originals will be muted.", "원본 트랙은 음소거됩니다.";
    pub(crate) const KEEPS_EDITS =
        "Edited audio moves to a muted track of its own.",
        "편집한 오디오는 음소거된 별도 트랙으로 옮깁니다.";
    pub(crate) const TRACKS = "Tracks", "트랙";
    pub(crate) const TAIL = "Tail", "테일";
    pub(crate) const TAIL_LENGTH = "Tail length", "테일 길이";
    pub(crate) const TAIL_OFF = "Off", "끔";
    pub(crate) const TAIL_AUTO = "Auto", "자동";
    pub(crate) const TAIL_FIXED = "Fixed", "고정";
    const TAIL_AT_MOST = "Up to {seconds} s", "최대 {seconds}초";
    const TAIL_EXACT = "{seconds} s", "{seconds}초";
    pub(crate) const NO_CLIPS = "No clips", "클립 없음";
    pub(crate) const ALL_MUTED = "All parts muted", "모든 파트 음소거됨";
    pub(crate) const FROZEN = "Frozen", "프리즈됨";
    pub(crate) const EDITED = "Edited", "편집됨";
    pub(crate) const UNFREEZE_TO_EDIT =
        "Unfreeze to edit devices",
        "장치를 편집하려면 프리즈를 해제하세요";
    pub(crate) const RECORDING_FROZEN =
        "Unfreeze the track before recording.",
        "녹음하기 전에 트랙 프리즈를 해제하세요.";
    pub(crate) const SELECT_CLIPS =
        "Bouncing needs selected clips. Split the range at its boundaries and select the clips.",
        "바운스할 클립을 선택하세요. 구간은 경계에서 나눈 뒤 클립을 선택하면 됩니다.";
    pub(crate) const CHOOSE_TRACK = "Choose at least one track.", "트랙을 하나 이상 선택하세요.";
    pub(crate) const CAPTURING = "Preparing…", "준비 중…";
    const RENDERING = "Rendering… {percent}%", "렌더링 중… {percent}%";
    pub(crate) const CANCELING = "Canceling…", "취소 중…";
    pub(crate) const STOP_PLAYBACK = "Stop playback first.", "재생을 먼저 멈추세요.";
    pub(crate) const STOP_MONITORING =
        "Turn off input monitoring first.",
        "입력 모니터링을 먼저 끄세요.";
    const DISARM = "Disarm “{track}” first.", "“{track}”의 녹음 대기를 먼저 해제하세요.";
    pub(crate) const BUSY = "Finish the current operation first.", "현재 작업을 먼저 마치세요.";
    pub(crate) const CHANGED =
        "The song changed, so nothing was applied. Close this and try again.",
        "곡이 바뀌어 적용하지 않았습니다. 창을 닫고 다시 시도하세요.";
    pub(crate) const CLOSE_BLOCKED =
        "Cancel and wait for cleanup before closing.",
        "닫으려면 먼저 취소하고 정리가 끝날 때까지 기다리세요.";
    const FAILED = "Rendering failed: {reason}", "렌더링하지 못했습니다: {reason}";
    const MISSING_MEDIA =
        "Missing audio files: {count}. Locate them from the Project menu first.",
        "없는 오디오 파일: {count}개. 프로젝트 메뉴에서 먼저 찾으세요.";
    const TRACK_ERROR = "{track}: {reason}", "{track}: {reason}";
}

pub(crate) fn tail_length(locale: Locale, tail: Tail) -> String {
    let seconds = tail.seconds();
    match tail {
        Tail::Off => TAIL_OFF.in_locale(locale).to_owned(),
        Tail::Auto(_) => sentence!(locale, TAIL_AT_MOST, seconds),
        Tail::Fixed(_) => sentence!(locale, TAIL_EXACT, seconds),
    }
}

pub(crate) fn rendering(locale: Locale, percent: u8) -> String {
    sentence!(locale, RENDERING, percent)
}

pub(crate) fn disarm(locale: Locale, track: &str) -> String {
    sentence!(locale, DISARM, track)
}

pub(crate) fn failed(locale: Locale, reason: &foil_audio::PrintError) -> String {
    match reason {
        foil_audio::PrintError::MissingMedia(count) => {
            sentence!(locale, MISSING_MEDIA, count)
        }
        reason => sentence!(locale, FAILED, reason),
    }
}

/// Why the edit was refused, after the name of the track that is in the way.
pub(crate) fn refused(
    locale: Locale,
    track: Option<&str>,
    error: &foil_project::session::EditError,
) -> String {
    let reason = super::clip_edit::edit_error(locale, error);
    match track {
        Some(track) => sentence!(locale, TRACK_ERROR, track, reason),
        None => reason,
    }
}
