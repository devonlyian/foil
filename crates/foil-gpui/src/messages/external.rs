use super::{Locale, Message, sentence};

// Access to the song is a permission, so packs never replace this copy.
pub(crate) const OPEN: Message = Message::new("External tools…", "외부 도구…");
pub(crate) const TITLE: Message = Message::new("External tools", "외부 도구");
pub(crate) const ENABLE: Message = Message::new(
    "Let other apps on this computer connect",
    "이 컴퓨터의 다른 앱 연결 허용",
);
pub(crate) const DISCLOSURE: Message = Message::new(
    "Connected apps can read track and clip names, MIDI notes and measurements from the open song, and may send them to their own AI provider. Audio is never shared.",
    "연결된 앱은 열린 곡의 트랙·클립 이름, MIDI 노트, 측정값을 읽을 수 있으며 자체 AI 제공자에게 보낼 수 있습니다. 오디오는 공유하지 않습니다.",
);
pub(crate) const REVIEWED: Message = Message::new(
    "Proposed edits wait in Assistant until you hear and apply them.",
    "제안된 편집은 어시스턴트에서 듣고 적용하기 전까지 곡을 바꾸지 않습니다.",
);
pub(crate) const ADDRESS: Message = Message::new("Address", "주소");
pub(crate) const OFF: Message = Message::new("Off", "꺼짐");
pub(crate) const STARTING: Message = Message::new("Starting…", "시작하는 중…");
pub(crate) const NOT_RUNNING: Message = Message::new("Not running", "실행 중이 아님");
pub(crate) const COPY: Message = Message::new("Copy connection settings", "연결 설정 복사");
pub(crate) const COPY_HINT: Message = Message::new(
    "Includes the access token. Paste it only into apps you trust.",
    "접근 토큰이 들어 있습니다. 신뢰하는 앱에만 붙여 넣으세요.",
);
pub(crate) const COPIED: Message = Message::new(
    "Connection settings copied. They include the access token.",
    "연결 설정을 복사했습니다. 접근 토큰이 들어 있습니다.",
);
pub(crate) const NEW_PORT: Message = Message::new("Use another port", "다른 포트 사용");
pub(crate) const REVOKE: Message = Message::new("Revoke access", "접근 취소");
pub(crate) const REVOKED: Message = Message::new(
    "Access revoked. Copy the connection settings again for apps you still use.",
    "접근을 취소했습니다. 계속 쓸 앱에는 연결 설정을 다시 복사하세요.",
);
pub(crate) const NO_CREDENTIALS: Message = Message::new(
    "Couldn’t reach the system credential store for the access token. Unlock it and try again.",
    "접근 토큰을 보관할 시스템 자격 증명 저장소에 접근할 수 없습니다. 잠금을 해제한 뒤 다시 시도하세요.",
);
pub(crate) const TOKEN_KEPT: Message = Message::new(
    "Couldn’t delete the access token, so external tools stay off. Unlock the system credential store and revoke access again.",
    "접근 토큰을 지울 수 없어 외부 도구를 꺼 두었습니다. 시스템 자격 증명 저장소의 잠금을 해제한 뒤 접근을 다시 취소하세요.",
);

pub(crate) fn allow_project(locale: Locale, project: &str) -> String {
    sentence!(
        locale,
        "Allow edit proposals for “{project}”",
        "‘{project}’에 편집 제안 허용"
    )
}

pub(crate) fn port_in_use(locale: Locale, port: u16) -> String {
    sentence!(
        locale,
        "Port {port} is in use by another app. Quit that app or use another port, then copy the settings again.",
        "다른 앱이 포트 {port}번을 사용 중입니다. 그 앱을 종료하거나 다른 포트를 사용한 뒤 설정을 다시 복사하세요."
    )
}

pub(crate) fn start_error(locale: Locale, error: &str) -> String {
    sentence!(
        locale,
        "Couldn’t start external tools.\n{error}",
        "외부 도구를 시작할 수 없습니다.\n{error}"
    )
}

pub(crate) fn author(locale: Locale, client: &str) -> String {
    sentence!(locale, "Proposed by {client}", "{client}의 제안")
}

pub(crate) fn arrived(locale: Locale, client: &str) -> String {
    sentence!(
        locale,
        "{client} proposed changes. Open Assistant to review them.",
        "{client}에서 변경을 제안했습니다. 어시스턴트에서 검토하세요."
    )
}

pub(crate) fn applied(locale: Locale, client: &str) -> String {
    sentence!(
        locale,
        "Apply changes from {client}",
        "{client}의 변경 적용"
    )
}
