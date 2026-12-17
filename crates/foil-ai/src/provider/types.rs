use std::{fmt, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::progress::WireDiagnostic;

/// Stable workspace-settings IDs, not display labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    Codex,
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "openrouter")]
    OpenRouter,
    Anthropic,
    Gemini,
    Ollama,
    LmStudio,
    LlamaCpp,
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
}

impl ProviderId {
    pub const ALL: [Self; 9] = [
        Self::Codex,
        Self::OpenAi,
        Self::OpenRouter,
        Self::Anthropic,
        Self::Gemini,
        Self::Ollama,
        Self::LmStudio,
        Self::LlamaCpp,
        Self::OpenAiCompatible,
    ];

    pub const fn default_local_url(self) -> Option<&'static str> {
        match self {
            Self::Ollama => Some("http://127.0.0.1:11434"),
            Self::LmStudio => Some("http://127.0.0.1:1234/v1"),
            Self::LlamaCpp => Some("http://127.0.0.1:8080"),
            _ => None,
        }
    }

    /// Codex rejects caller-supplied token caps; enforce the call and wall-time budget instead.
    pub const fn can_limit_output_tokens(self) -> bool {
        !matches!(self, Self::Codex)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::OpenAi => "openai",
            Self::OpenRouter => "openrouter",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Ollama => "ollama",
            Self::LmStudio => "lm-studio",
            Self::LlamaCpp => "llama-cpp",
            Self::OpenAiCompatible => "openai-compatible",
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMethod {
    CodexLogin,
    OpenRouterPkce,
    ApiKey,
    Local,
}

impl AuthMethod {
    pub(crate) const fn stores_key(self) -> bool {
        matches!(self, Self::ApiKey | Self::OpenRouterPkce)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConnectionId(Uuid);

impl ConnectionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub(crate) fn uuid_bytes(self) -> [u8; 16] {
        *self.0.as_bytes()
    }
}

impl Default for ConnectionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Settings only. A credential is associated with an ID, not included here.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionProfile {
    pub id: ConnectionId,
    pub provider: ProviderId,
    pub label: String,
    pub auth_method: AuthMethod,
    /// Required for OpenAI-compatible; optional numeric-loopback HTTP(S) override for
    /// Ollama, LM Studio and llama.cpp. The built-in adapters add `/api` or `/v1` if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
}

impl ConnectionProfile {
    pub fn new(provider: ProviderId, label: String, auth_method: AuthMethod) -> Self {
        Self {
            id: ConnectionId::new(),
            provider,
            label,
            auth_method,
            base_url: None,
            model: None,
            pricing: None,
        }
    }
}

impl fmt::Debug for ConnectionProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionProfile")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("auth_method", &self.auth_method)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPricing {
    pub input_usd_per_token: f64,
    pub output_usd_per_token: f64,
}

impl ModelPricing {
    pub(crate) fn valid(self) -> bool {
        [self.input_usd_per_token, self.output_usd_per_token]
            .into_iter()
            .all(|price| price.is_finite() && price >= 0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Supported,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub provider: ProviderId,
    pub id: String,
    pub display_name: String,
    pub structured_output: Support,
    /// Whether the selected model advertises native function tools.
    pub native_tools: Support,
    pub pricing: Option<ModelPricing>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub local: bool,
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRestriction {
    AutomaticRouting,
    NotTextModel,
    NativeToolsUnsupported,
}

impl ModelInfo {
    /// A catalog entry can be shown even when Foil cannot use it.
    pub fn restriction(&self) -> Option<ModelRestriction> {
        super::model_restriction(self.provider, &self.id)
    }

    /// Reason an Assistant mode that needs tools cannot use this model.
    pub fn assistant_write_restriction(&self) -> Option<ModelRestriction> {
        self.restriction().or_else(|| {
            (self.native_tools == Support::Unsupported)
                .then_some(ModelRestriction::NativeToolsUnsupported)
        })
    }
}

#[derive(Clone)]
pub struct ModelCursor(pub(super) super::ConnectionGeneration, pub(super) String);

pub struct ModelPage {
    pub models: Vec<ModelInfo>,
    pub next: Option<ModelCursor>,
}

/// A built-in loopback catalog that answered a discovery request.
pub struct LocalDiscovery {
    pub provider: ProviderId,
    /// Address of the probed default, not an existing profile's override.
    pub base_url: &'static str,
    pub models: Vec<ModelInfo>,
}

pub struct ModelRequest {
    pub connection: ConnectionId,
    pub model: String,
    pub instructions: String,
    pub messages: Vec<ModelMessage>,
    pub tools: Vec<ToolSpec>,
    pub tool_choice: ToolChoice,
    pub output_schema: Option<Value>,
    pub max_output_tokens: Option<u32>,
}

#[derive(Clone)]
pub enum ModelMessage {
    User {
        text: String,
    },
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
        replay: Option<ProviderReplay>,
    },
    ToolResult {
        call_id: String,
        output_json: String,
    },
}

/// Provider-owned model output needed for a stateless continuation. Never displayed or persisted.
#[derive(Clone)]
pub struct ProviderReplay(ProviderId, Arc<Value>);

impl ProviderReplay {
    pub(super) fn new(provider: ProviderId, payload: Value) -> Self {
        Self(provider, Arc::new(payload))
    }

    pub(super) fn for_provider(&self, provider: ProviderId) -> Option<&Value> {
        (self.0 == provider).then_some(self.1.as_ref())
    }
}

#[derive(Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolChoice {
    Auto,
    Required,
    None,
}

impl ToolChoice {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Required => "required",
            Self::None => "none",
        }
    }
}

#[derive(Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

impl ModelRequest {
    pub(super) fn has_tools(&self) -> bool {
        !self.tools.is_empty() && self.tool_choice != ToolChoice::None
    }

    /// Attach a typed JSON response contract. The caller remains responsible for
    /// limiting its schema keywords to the subset accepted by its chosen model.
    pub fn with_schema<T: schemars::JsonSchema>(mut self) -> Self {
        let mut schema = schemars::schema_for!(T).to_value();
        if let Some(object) = schema.as_object_mut() {
            object.remove("$schema");
        }
        self.output_schema = Some(schema);
        self
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    Completed,
    ToolCalls,
}

pub struct ModelReply {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub replay: Option<ProviderReplay>,
    pub usage: Usage,
    pub finish_reason: FinishReason,
}

impl fmt::Debug for ModelReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelReply")
            .field("usage", &self.usage)
            .field("finish_reason", &self.finish_reason)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
    Ready,
    MissingCredential,
    /// The compatible API does not implement model discovery; no text was sent.
    KeyStoredUnverified,
    /// A keyless compatible API is reachable but has no catalog endpoint.
    CatalogUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyVerification {
    Catalog,
    /// Explicit opt-in to a potentially billable, fixed, non-project JSON request.
    FixedJsonProbe,
}

/// Localization key for the warning shown before every Codex login:
/// "This is an unofficial route. OpenAI may change or block it. Use at your own risk."
pub const CODEX_LOGIN_RISK_WARNING_KEY: &str = "connections.codex.unofficial_login_warning";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexRiskAcknowledgement {
    NotAcknowledged,
    Acknowledged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexLoginMethod {
    /// Loopback login, with device-code fallback if neither authorized port is usable.
    Browser,
    DeviceCode,
}

/// Unverified routing/display information from this connection's access token.
#[derive(Clone)]
pub struct CodexAccount {
    pub(super) account_id: String,
    pub(super) plan_type: Option<String>,
    pub(super) residency: Option<String>,
}

impl CodexAccount {
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    pub fn plan_type(&self) -> Option<&str> {
        self.plan_type.as_deref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Action {
    #[error("connection no longer exists; select a connection")]
    Disconnected,
    #[error("connection already exists or is pending credential cleanup")]
    DuplicateConnection,
    #[error("invalid connection settings; review provider, authentication and endpoint")]
    InvalidProfile,
    #[error("changing provider, authentication or endpoint requires a new connection")]
    NewConnectionRequired,
    #[error("select a model and valid text/JSON request limits")]
    InvalidRequest,
    #[error("operation cancelled")]
    Cancelled,
    #[error("too many active operations; try again explicitly")]
    Busy,
    #[error("model runtime unavailable; restart Foil")]
    RuntimeUnavailable,
    #[error("sign in or replace the connection credential")]
    Reconnect,
    #[error("acknowledge the unofficial Codex login warning before continuing")]
    CodexRiskAcknowledgementRequired,
    #[error("OS credential storage unavailable; unlock it and retry")]
    CredentialStore,
    #[error("local credential deletion failed; retry local deletion")]
    DeleteCredential,
    #[error("connection settings could not be published; retry saving")]
    SaveSettings,
    #[error("rate limit reached; wait before retrying")]
    RateLimited,
    #[error("subscription usage or billing limit reached; check your ChatGPT plan and usage")]
    UsageLimit,
    #[error("request failed; check the connection and retry explicitly")]
    Retry,
    #[error("request expired; retry explicitly")]
    TimedOut,
    #[error("response exceeded the 4 MiB limit")]
    ResponseTooLarge,
    #[error("unexpected provider response; select a supported model or retry explicitly")]
    InvalidResponse,
    #[error("the selected model does not support JSON schema output")]
    SchemaUnsupported,
    #[error("the selected model does not support native tools; choose a model with tool support")]
    ToolsUnsupported,
    #[error("model declined the request or did not complete its output")]
    Incomplete,
    #[error("model discovery is unavailable; enter a model ID explicitly")]
    CatalogUnavailable,
    #[error("login was denied or the callback could not be verified; start a new login")]
    LoginRejected,
}

/// Provider diagnostics deliberately contain no upstream error message, credentials, or user input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub provider: Option<ProviderId>,
    pub status: Option<u16>,
    pub action: Action,
    context: Option<Arc<ErrorContext>>,
}

impl ProviderError {
    pub const fn new(provider: ProviderId, action: Action) -> Self {
        Self {
            provider: Some(provider),
            status: None,
            action,
            context: None,
        }
    }

    pub const fn general(action: Action) -> Self {
        Self {
            provider: None,
            status: None,
            action,
            context: None,
        }
    }

    pub(crate) fn timeout(
        provider: ProviderId,
        limit: TimeoutLimit,
        elapsed: Duration,
        last_event: Option<&'static str>,
    ) -> Self {
        Self {
            context: Some(Arc::new(ErrorContext {
                timeout: Some(TimeLimitDetail {
                    limit,
                    elapsed,
                    last_event,
                    stream: matches!(
                        limit,
                        TimeoutLimit::FirstStreamEvent | TimeoutLimit::StreamIdle
                    ) || (provider == ProviderId::Codex
                        && limit == TimeoutLimit::AssistantWall),
                }),
                ..ErrorContext::default()
            })),
            ..Self::new(provider, Action::TimedOut)
        }
    }

    /// Safe supplementary detail for the localized recovery message.
    pub fn detail(&self) -> Option<impl fmt::Display + '_> {
        (self.status.is_some() || self.context.is_some()).then_some(ErrorDetail(self))
    }

    pub(super) fn with_wire(mut self, wire: WireDiagnostic) -> Self {
        self.status = self.status.or(wire.status);
        Arc::make_mut(self.context.get_or_insert_with(Arc::default)).wire = Some(wire);
        self
    }

    pub(super) fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    pub(super) fn with_expectation(
        mut self,
        event: Option<&str>,
        expectation: &'static str,
    ) -> Self {
        let context = Arc::make_mut(self.context.get_or_insert_with(Arc::default));
        context.event = event.and_then(event_identifier);
        context.expectation = Some(expectation);
        self
    }

    pub(super) fn with_upstream(mut self, body: &Value) -> Self {
        let envelope = body
            .get("error")
            .filter(|value| value.is_object())
            .or_else(|| body.get("detail").filter(|value| value.is_object()))
            .unwrap_or(body);
        let error_type = envelope["type"]
            .as_str()
            .or_else(|| envelope["status"].as_str())
            .and_then(safe_error_id);
        let code = envelope["code"]
            .as_str()
            .or_else(|| body.get("error")?.as_str())
            .and_then(safe_error_id);
        let param = envelope["param"]
            .as_str()
            .filter(|param| parameter_path(param))
            .map(Into::into);
        if error_type.is_some() || code.is_some() || param.is_some() {
            let context = Arc::make_mut(self.context.get_or_insert_with(Arc::default));
            context.error_type = error_type;
            context.code = code;
            context.param = param;
        }
        self
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(provider) = self.provider {
            write!(f, "{provider}: ")?;
        }
        if let Some(status) = self.status {
            write!(f, "HTTP {status}: ")?;
        }
        self.action.fmt(f)?;
        if let Some(context) = &self.context {
            write!(f, " ({context})")?;
        }
        Ok(())
    }
}

impl std::error::Error for ProviderError {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ErrorContext {
    error_type: Option<&'static str>,
    code: Option<&'static str>,
    param: Option<Box<str>>,
    event: Option<&'static str>,
    expectation: Option<&'static str>,
    timeout: Option<TimeLimitDetail>,
    wire: Option<WireDiagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeoutLimit {
    AssistantWall,
    FirstStreamEvent,
    StreamIdle,
    Connect,
    HttpRequest,
}

impl TimeoutLimit {
    fn label(self) -> &'static str {
        match self {
            Self::AssistantWall => "Assistant wall budget",
            Self::FirstStreamEvent => "first SSE event timeout",
            Self::StreamIdle => "SSE idle timeout",
            Self::Connect => "connection timeout",
            Self::HttpRequest => "HTTP request timeout",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TimeLimitDetail {
    limit: TimeoutLimit,
    elapsed: Duration,
    last_event: Option<&'static str>,
    stream: bool,
}

impl fmt::Display for ErrorContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut separator = "";
        if let Some(timeout) = &self.timeout {
            write!(
                f,
                "{} · {:.1} s elapsed",
                timeout.limit.label(),
                timeout.elapsed.as_secs_f64()
            )?;
            if let Some(event) = timeout.last_event {
                write!(f, " · last SSE event: {event}")?;
            } else if timeout.stream {
                f.write_str(" · no SSE event received")?;
            }
            separator = " · ";
        }
        if let Some(expectation) = self.expectation {
            f.write_str(separator)?;
            if let Some(event) = &self.event {
                write!(f, "{event}: ")?;
            }
            f.write_str(expectation)?;
            separator = " · ";
        }
        for (label, value) in [
            ("type", self.error_type),
            ("code", self.code),
            ("param", self.param.as_deref()),
        ] {
            if let Some(value) = value {
                write!(f, "{separator}{label}={value}")?;
                separator = " · ";
            }
        }
        if let Some(wire) = &self.wire {
            write!(f, "{separator}{wire}")?;
        }
        Ok(())
    }
}

struct ErrorDetail<'a>(&'a ProviderError);

impl fmt::Display for ErrorDetail<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(status) = self.0.status {
            write!(f, "HTTP {status}")?;
        }
        if let Some(context) = &self.0.context {
            if self.0.status.is_some() {
                f.write_str(" · ")?;
            }
            context.fmt(f)?;
        }
        Ok(())
    }
}

// A generic ASCII check alone would accept a reflected API key or account ID.
// Error identifiers are copied only from this provider vocabulary, never from
// arbitrary text in the error envelope.
fn safe_error_id(value: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "access_denied",
        "account_deactivated",
        "api_connection_error",
        "api_error",
        "authentication_error",
        "billing_hard_limit_reached",
        "content_filter",
        "context_length_exceeded",
        "deviceauth_authorization_pending",
        "expired_token",
        "incomplete",
        "insufficient_quota",
        "internal_server_error",
        "invalid_api_key",
        "invalid_client",
        "invalid_grant",
        "invalid_function_parameters",
        "invalid_json",
        "invalid_json_schema",
        "invalid_parameter",
        "invalid_request",
        "invalid_request_error",
        "invalid_tool_arguments",
        "invalid_value",
        "missing_required_parameter",
        "model_not_found",
        "not_found_error",
        "overloaded_error",
        "permission_denied",
        "permission_error",
        "rate_limit_error",
        "rate_limit_exceeded",
        "request_too_large",
        "server_error",
        "slow_down",
        "tool_call_error",
        "turn_rate_limit_exceeded",
        "unsupported_parameter",
        "unsupported_value",
        "usage_limit_reached",
        "usage_not_included",
        "FAILED_PRECONDITION",
        "INTERNAL",
        "INVALID_ARGUMENT",
        "NOT_FOUND",
        "PERMISSION_DENIED",
        "RESOURCE_EXHAUSTED",
        "UNAUTHENTICATED",
        "UNAVAILABLE",
    ];
    KNOWN.iter().copied().find(|&known| known == value)
}

pub(super) fn event_identifier(value: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "error",
        "response.created",
        "response.queued",
        "response.in_progress",
        "response.content_part.added",
        "response.content_part.done",
        "response.reasoning_text.delta",
        "response.reasoning_summary_text.delta",
        "response.reasoning_summary_text.done",
        "response.reasoning_summary_part.added",
        "response.reasoning_summary_part.done",
        "response.output_item.added",
        "response.output_item.done",
        "response.output_text.delta",
        "response.output_text.done",
        "response.function_call_arguments.delta",
        "response.function_call_arguments.done",
        "response.refusal.delta",
        "response.refusal.done",
        "response.completed",
        "response.done",
        "response.incomplete",
        "response.failed",
        "response.cancelled",
    ];
    KNOWN.iter().copied().find(|&known| known == value)
}

fn parameter_path(mut path: &str) -> bool {
    const FIELDS: &[&str] = &[
        "additionalProperties",
        "arguments",
        "call_id",
        "content",
        "contents",
        "context",
        "description",
        "effort",
        "function",
        "functionDeclarations",
        "generationConfig",
        "id",
        "include",
        "input",
        "instructions",
        "items",
        "json_schema",
        "max_output_tokens",
        "max_tokens",
        "messages",
        "metadata",
        "model",
        "name",
        "output",
        "output_config",
        "parallel_tool_calls",
        "parameters",
        "parts",
        "previous_response_id",
        "prompt_cache_key",
        "properties",
        "reasoning",
        "required",
        "response_format",
        "role",
        "schema",
        "store",
        "stream",
        "strict",
        "summary",
        "temperature",
        "text",
        "tool_choice",
        "tools",
        "top_p",
        "type",
        "verbosity",
    ];
    if path.len() > 64 {
        return false;
    }
    loop {
        let len = path.find(['.', '[']).unwrap_or(path.len());
        let (field, rest) = path.split_at(len);
        if !FIELDS.contains(&field) {
            return false;
        }
        path = rest;
        while let Some(rest) = path.strip_prefix('[') {
            let Some((index, rest)) = rest.split_once(']') else {
                return false;
            };
            if !(1..=5).contains(&index.len()) || !index.bytes().all(|byte| byte.is_ascii_digit()) {
                return false;
            }
            path = rest;
        }
        if path.is_empty() {
            return true;
        }
        let Some(rest) = path.strip_prefix('.') else {
            return false;
        };
        path = rest;
    }
}

pub(super) const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_OUTPUT_TOKENS: u32 = 8192;
