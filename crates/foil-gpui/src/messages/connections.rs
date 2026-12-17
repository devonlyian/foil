use foil_ai::provider::{
    Action, ConnectionStatus, ModelInfo, ModelRestriction, ProviderError, ProviderId, Support,
};
use gpui_kit::App;

use super::{Locale, Message, sentence};

pub(crate) const TITLE: Message = Message::new("Connections", "연결");
pub(crate) const OPEN: Message = Message::new("Connections…", "연결…");
pub(crate) const BACK: Message = Message::new("Back to settings", "설정으로 돌아가기");
pub(crate) const ADD: Message = Message::new("Add connection…", "연결 추가…");
pub(crate) const PICK_PROVIDER: Message = Message::new("Choose a provider", "공급자 선택");
pub(crate) const NONE: Message = Message::new("No model selected", "선택한 모델 없음");
pub(crate) const EMPTY: Message = Message::new(
    "Add a connection to choose an Assistant model. Music editing is available without a connection.",
    "어시스턴트 모델을 선택하려면 연결을 추가하세요. 연결 없이도 음악을 편집할 수 있습니다.",
);
pub(crate) const NAME: Message = Message::new("Connection name", "연결 이름");
pub(crate) const KEY: Message = Message::new("API key", "API 키");
pub(crate) const BASE_URL: Message = Message::new(
    "API base URL (including version path)",
    "API 기본 URL(버전 경로 포함)",
);
pub(crate) const ENDPOINT: Message = Message::new(
    "Use HTTPS with an API key, or a numeric loopback address without a key. To change this address, add a new connection.",
    "API 키를 사용하는 HTTPS 주소 또는 키 없이 숫자로 된 루프백 주소를 사용하세요. 주소를 바꾸려면 새 연결을 추가하세요.",
);
pub(crate) const SAVE_KEY: Message = Message::new("Validate and save", "검증 후 저장");
pub(crate) const PROBE_AND_SAVE_KEY: Message =
    Message::new("Send JSON test and save", "JSON 테스트 후 저장");
pub(crate) const ADD_LOCAL: Message = Message::new("Add local connection", "로컬 연결 추가");
pub(crate) const LOCAL_AUTH: Message = Message::new("Connect without a key…", "키 없이 연결…");
pub(crate) const KEY_AUTH: Message = Message::new("Use an API key…", "API 키 사용…");
pub(crate) const LOGIN_AUTH: Message = Message::new("Use browser login…", "브라우저 로그인 사용…");
pub(crate) const SIGN_IN: Message = Message::new("Sign in", "로그인");
pub(crate) const SIGN_IN_AGAIN: Message = Message::new("Sign in again…", "다시 로그인…");
pub(crate) const CODEX_LOGIN_RISK_WARNING: Message = Message::new(
    "Foil uses an unofficial route to sign in to Codex. OpenAI may change or block it. Use it at your own risk.",
    "Foil은 비공식 경로로 Codex에 로그인합니다. OpenAI가 이 경로를 변경하거나 차단할 수 있습니다. 위험을 감수할 경우에만 사용하세요.",
);
pub(crate) const CODEX_ACKNOWLEDGE: Message = Message::new(
    "I understand and accept the risk",
    "위험을 이해하고 감수합니다",
);
pub(crate) const CODEX_BROWSER: Message = Message::new("Sign in in browser", "브라우저에서 로그인");
pub(crate) const CODEX_DEVICE: Message = Message::new("Use a device code", "기기 코드 사용");
pub(crate) const CODEX_DEVICE_HELP: Message = Message::new(
    "Open the verification page and enter this code.",
    "인증 페이지를 열고 이 코드를 입력하세요.",
);
pub(crate) const DEVICE_WAIT: Message =
    Message::new("Waiting for device verification", "기기 인증 대기 중");
pub(crate) const COPY_DEVICE_CODE: Message = Message::new("Copy code", "코드 복사");
pub(crate) const COPY_VERIFICATION_URL: Message =
    Message::new("Copy verification URL", "인증 URL 복사");
pub(crate) const UNKNOWN_PLAN: Message = Message::new(
    "Codex plan not reported by the token",
    "토큰에 Codex 요금제가 표시되지 않음",
);
pub(crate) const FIND_LOCAL: Message = Message::new("Find local models", "로컬 모델 찾기");
pub(crate) const FINDING_LOCAL: Message =
    Message::new("Looking for local models", "로컬 모델 검색 중");
pub(crate) const RESPONDING_LOCAL: Message =
    Message::new("Responding local engines", "응답한 로컬 엔진");
pub(crate) const NO_LOCAL: Message = Message::new(
    "No local engines responded. Start your engine and try again, or enter its address manually.",
    "응답한 로컬 엔진이 없습니다. 엔진을 시작한 뒤 다시 찾거나 주소를 직접 입력하세요.",
);
pub(crate) const MANUAL_PROVIDER: Message = Message::new("Set up manually", "직접 설정");
pub(crate) const LOCAL_ENDPOINT: Message = Message::new(
    "Use a numeric loopback address. Leave the default address in place unless the engine uses a different one.",
    "숫자로 된 루프백 주소를 사용하세요. 엔진 주소가 다르지 않다면 기본 주소를 그대로 두세요.",
);
pub(crate) const OPENROUTER_LOGIN: Message = Message::new(
    "Sign in to OpenRouter in your browser. Foil stores the resulting key in your system’s credential store.",
    "브라우저에서 OpenRouter에 로그인하세요. 발급된 키는 시스템 자격 증명 저장소에 보관됩니다.",
);
pub(crate) const CHECK_STATUS: Message = Message::new("Check sign-in", "인증 확인");
pub(crate) const CHECK_MODEL: Message = Message::new("Check connection…", "연결 확인…");
pub(crate) const PROBE: Message = Message::new("Send JSON test", "JSON 테스트 전송");
pub(crate) const BILLING: Message = Message::new(
    "This sends one fixed JSON test to the displayed provider and model. No music or conversation is sent. The provider may charge for it.",
    "표시된 공급자와 모델에 고정된 JSON 테스트를 한 번 전송합니다. 음악이나 대화는 전송하지 않으며, 공급자가 요금을 청구할 수 있습니다.",
);
pub(crate) const BILLING_KEY: Message = Message::new(
    "If the endpoint does not list models, enter a model ID and use the JSON test instead. It sends one fixed test, no music or conversation. The provider may charge for it.",
    "이 주소에서 모델 목록을 제공하지 않으면 모델 ID를 입력하고 JSON 테스트를 사용하세요. 음악이나 대화 없이 고정 테스트만 한 번 전송하며, 공급자가 요금을 청구할 수 있습니다.",
);
pub(crate) const PROBE_PASSED: Message = Message::new(
    "The model returned the expected JSON.",
    "모델에서 예상한 JSON 응답을 받았습니다.",
);
pub(crate) const REPLACE_KEY: Message = Message::new("Replace key…", "키 교체…");
pub(crate) const DISCONNECT: Message = Message::new("Disconnect…", "연결 해제…");
pub(crate) const CONFIRM_DISCONNECT: Message =
    Message::new("Disconnect from Foil", "Foil에서 연결 해제");
pub(crate) const DISCONNECT_NOTE: Message = Message::new(
    "This stops requests and removes the connection and any local key from Foil. It does not revoke a remote key.",
    "요청을 중단하고 Foil에서 연결과 로컬 키를 제거합니다. 원격 키는 폐기하지 않습니다.",
);
pub(crate) const CODEX_DISCONNECT_NOTE: Message = Message::new(
    "This stops requests and deletes Foil’s local Codex tokens. It does not sign you out of ChatGPT.",
    "요청을 중단하고 Foil에 저장된 Codex 토큰을 삭제합니다. ChatGPT에서는 로그아웃되지 않습니다.",
);
pub(crate) const RETRY_DELETE: Message = Message::new(
    "Retry local credential deletion",
    "로컬 자격 증명 삭제 재시도",
);
pub(crate) const NO_ACCESS: Message = Message::new(
    "Access stopped. Retry disconnecting to remove this profile.",
    "접근을 중단했습니다. 이 프로필을 제거하려면 연결 해제를 다시 시도하세요.",
);
pub(crate) const MODEL: Message = Message::new("Model", "모델");
pub(crate) const MODEL_ID: Message = Message::new("Model ID", "모델 ID");
pub(crate) const USE_MODEL: Message = Message::new("Use model", "모델 사용");
pub(crate) const MANUAL_MODEL: Message = Message::new("Enter model ID…", "모델 ID 입력…");
pub(crate) const REFRESH: Message = Message::new("Refresh models", "모델 새로고침");
pub(crate) const LOAD_MORE: Message = Message::new("Load more models", "모델 더 불러오기");
pub(crate) const SEARCH: Message = Message::new("Search loaded models", "불러온 모델 검색");
pub(crate) const NO_MATCH: Message = Message::new(
    "No matching models in the loaded results.",
    "불러온 결과에 일치하는 모델이 없습니다.",
);
pub(crate) const PREV_RESULTS: Message = Message::new("Previous results", "이전 결과");
pub(crate) const NEXT_RESULTS: Message = Message::new("Next results", "다음 결과");
pub(crate) const NO_CATALOG: Message = Message::new(
    "Refresh to load the model list. Foil never selects a replacement automatically.",
    "모델 목록을 불러오려면 새로고침하세요. Foil은 다른 모델을 자동으로 선택하지 않습니다.",
);
pub(crate) const BROWSER_WAIT: Message =
    Message::new("Waiting for browser sign-in", "브라우저 로그인 대기 중");
pub(crate) const CHECKING: Message = Message::new("Checking connection", "연결 확인 중");
pub(crate) const KEYCHAIN_WAIT: Message =
    Message::new("Waiting for keychain access…", "키체인 접근 허용 대기 중…");
pub(crate) const LOADING_MODELS: Message = Message::new("Loading models", "모델 불러오는 중");
pub(crate) const SAVING: Message = Message::new("Saving connection settings", "연결 설정 저장 중");
pub(crate) const REMOVING: Message = Message::new("Removing local connection", "로컬 연결 제거 중");
pub(crate) const STOPPED: Message = Message::new("Stopped", "중단됨");
pub(crate) const STOPPING: Message = Message::new("Stopping", "중단 중");
pub(crate) const MISSING_FIELDS: Message = Message::new(
    "Fill in the required fields to continue.",
    "계속하려면 필수 항목을 입력하세요.",
);

pub(crate) fn provider(provider: ProviderId) -> Message {
    match provider {
        ProviderId::Codex => Message::new("Codex", "Codex"),
        ProviderId::OpenAi => Message::new("OpenAI", "OpenAI"),
        ProviderId::OpenRouter => Message::new("OpenRouter", "OpenRouter"),
        ProviderId::Anthropic => Message::new("Anthropic", "Anthropic"),
        ProviderId::Gemini => Message::new("Gemini", "Gemini"),
        ProviderId::Ollama => Message::new("Ollama", "Ollama"),
        ProviderId::LmStudio => Message::new("LM Studio", "LM Studio"),
        ProviderId::LlamaCpp => Message::new("llama.cpp", "llama.cpp"),
        ProviderId::OpenAiCompatible => Message::new("OpenAI-compatible", "OpenAI 호환"),
    }
}

pub(crate) fn capability(model: &ModelInfo) -> Message {
    match model.assistant_write_restriction() {
        Some(ModelRestriction::AutomaticRouting) => {
            Message::new("Automatic routing not supported", "자동 모델 선택 미지원")
        }
        Some(ModelRestriction::NotTextModel) => {
            Message::new("Not a text model", "텍스트 모델 아님")
        }
        Some(ModelRestriction::NativeToolsUnsupported) => NO_ASSISTANT_WRITES,
        None if model.native_tools == Support::Supported => {
            Message::new("Assistant tools", "어시스턴트 도구")
        }
        None => Message::new("Tool support unverified", "도구 지원 미확인"),
    }
}

pub(crate) const NO_ASSISTANT_TOOLS: Message = Message::new(
    "No native tool support. Use Ask or choose another model.",
    "네이티브 도구를 지원하지 않습니다. 질문 모드를 사용하거나 다른 모델을 선택하세요.",
);
const NO_ASSISTANT_WRITES: Message = Message::new(
    "Assistant edits unavailable: no native tool support.",
    "어시스턴트 편집 불가: 네이티브 도구를 지원하지 않습니다.",
);

pub(crate) fn codex_plan(locale: Locale, plan: Option<&str>) -> String {
    plan.map_or_else(
        || UNKNOWN_PLAN.in_locale(locale).to_owned(),
        |plan| {
            sentence!(
                locale,
                "Codex plan (reported by the token): {}",
                "Codex 요금제(토큰에 표시된 값): {}",
                plan
            )
        },
    )
}

pub(crate) fn status(status: ConnectionStatus) -> Message {
    match status {
        ConnectionStatus::Ready => {
            Message::new("Connection is ready.", "연결을 사용할 수 있습니다.")
        }
        ConnectionStatus::MissingCredential => error(Action::Reconnect),
        ConnectionStatus::KeyStoredUnverified => Message::new(
            "Key is stored locally, but the endpoint does not list models. Check the selected model to verify access.",
            "키는 로컬에 저장되었지만 이 주소에서 모델 목록을 제공하지 않습니다. 선택한 모델을 확인해 접속을 검증하세요.",
        ),
        ConnectionStatus::CatalogUnavailable => error(Action::CatalogUnavailable),
    }
}

pub(crate) fn diagnostic(error: &ProviderError, cx: &App) -> String {
    diagnostic_in(error, Locale::get(cx))
}

pub(crate) fn diagnostic_in(error: &ProviderError, locale: Locale) -> String {
    const DETAILS: Message = Message::new("Details:", "자세한 정보:");
    let recovery = self::error(error.action).in_locale(locale);
    let mut notice = match error.provider {
        Some(provider_id) => format!("{} · {recovery}", provider(provider_id).in_locale(locale)),
        None => recovery.to_owned(),
    };
    if let Some(detail) = error.detail() {
        notice.push('\n');
        notice.push_str(DETAILS.in_locale(locale));
        notice.push(' ');
        notice.push_str(&detail.to_string());
    }
    notice
}

#[test]
fn connections_localizes_the_separate_provider_details_line() {
    let mut error = ProviderError::new(ProviderId::Codex, Action::InvalidResponse);
    for (locale, label) in [(Locale::En, "Details:"), (Locale::Ko, "자세한 정보:")] {
        assert_eq!(diagnostic_in(&error, locale).lines().count(), 1);
        error.status = Some(422);
        assert_eq!(
            diagnostic_in(&error, locale).lines().nth(1).unwrap(),
            format!("{label} HTTP 422"),
        );
        error.status = None;
    }
}

fn error(action: Action) -> Message {
    match action {
        Action::Disconnected => NO_ACCESS,
        Action::DuplicateConnection => Message::new(
            "This connection already exists or awaits local credential deletion.",
            "이 연결이 이미 있거나 로컬 자격 증명 삭제를 기다리고 있습니다.",
        ),
        Action::InvalidProfile => Message::new(
            "Check the connection name, authentication method, address and model ID.",
            "연결 이름, 인증 방식, 주소, 모델 ID를 확인하세요.",
        ),
        Action::NewConnectionRequired => Message::new(
            "Add a new connection to change the provider, authentication method or address.",
            "공급자, 인증 방식 또는 주소를 바꾸려면 새 연결을 추가하세요.",
        ),
        Action::InvalidRequest => Message::new(
            "Select a valid text model and try again.",
            "사용할 수 있는 텍스트 모델을 선택한 뒤 다시 시도하세요.",
        ),
        Action::Cancelled => STOPPED,
        Action::Busy => Message::new(
            "Too many operations are running. Try again when one finishes.",
            "실행 중인 작업이 너무 많습니다. 작업이 끝나면 다시 시도하세요.",
        ),
        Action::RuntimeUnavailable => Message::new(
            "The connection service is unavailable. Restart Foil and try again.",
            "연결 서비스를 사용할 수 없습니다. Foil을 다시 시작한 뒤 시도하세요.",
        ),
        Action::Reconnect => Message::new(
            "Sign in or replace the connection credential.",
            "로그인하거나 연결 자격 증명을 교체하세요.",
        ),
        Action::CodexRiskAcknowledgementRequired => CODEX_LOGIN_RISK_WARNING,
        Action::CredentialStore => Message::new(
            "Couldn’t save or read the credential. Unlock the system credential store and try again.",
            "자격 증명을 저장하거나 읽지 못했습니다. 시스템 자격 증명 저장소의 잠금을 해제하고 다시 시도하세요.",
        ),
        Action::DeleteCredential => Message::new(
            "Couldn’t remove the local credential. Retry local credential deletion; the old connection cannot be used.",
            "로컬 자격 증명을 삭제하지 못했습니다. 로컬 삭제를 다시 시도하세요. 이전 연결은 사용할 수 없습니다.",
        ),
        Action::SaveSettings => Message::new(
            "Couldn’t save connection settings. Check that Foil’s settings file is writable and try again.",
            "연결 설정을 저장하지 못했습니다. Foil 설정 파일에 쓸 수 있는지 확인한 뒤 다시 시도하세요.",
        ),
        Action::RateLimited => Message::new(
            "The provider limit was reached. Check usage limits before retrying.",
            "공급자의 사용 한도에 도달했습니다. 다시 시도하기 전에 사용 한도를 확인하세요.",
        ),
        Action::UsageLimit => Message::new(
            "The Codex usage or billing limit was reached. Check your ChatGPT plan and usage.",
            "Codex 사용량 또는 결제 한도에 도달했습니다. ChatGPT 요금제와 사용량을 확인하세요.",
        ),
        Action::Retry | Action::TimedOut => Message::new(
            "The request didn’t finish. Check the connection and try again.",
            "요청을 완료하지 못했습니다. 연결 상태를 확인한 뒤 다시 시도하세요.",
        ),
        Action::ResponseTooLarge => Message::new(
            "The response exceeded 4 MiB.",
            "응답 크기가 4 MiB를 초과했습니다.",
        ),
        Action::InvalidResponse => Message::new(
            "The provider returned an unexpected response. Check the model or try again.",
            "공급자가 예상과 다른 응답을 반환했습니다. 모델을 확인하거나 다시 시도하세요.",
        ),
        Action::SchemaUnsupported => Message::new(
            "The selected model does not support structured JSON output.",
            "선택한 모델은 구조화된 JSON 출력을 지원하지 않습니다.",
        ),
        Action::ToolsUnsupported => NO_ASSISTANT_TOOLS,
        Action::Incomplete => Message::new(
            "The model declined the test or didn’t finish its reply.",
            "모델이 테스트를 거부했거나 응답을 끝내지 못했습니다.",
        ),
        Action::CatalogUnavailable => Message::new(
            "This endpoint doesn’t list models. Enter a model ID directly.",
            "이 주소는 모델 목록을 제공하지 않습니다. 모델 ID를 직접 입력하세요.",
        ),
        Action::LoginRejected => Message::new(
            "Sign-in was denied or could not be verified. Start a new sign-in.",
            "로그인이 거부되었거나 확인하지 못했습니다. 다시 로그인하세요.",
        ),
    }
}
