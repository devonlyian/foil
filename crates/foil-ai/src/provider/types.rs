use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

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
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
}

impl ProviderId {
    pub const ALL: [Self; 7] = [
        Self::Codex,
        Self::OpenAi,
        Self::OpenRouter,
        Self::Anthropic,
        Self::Gemini,
        Self::Ollama,
        Self::OpenAiCompatible,
    ];

    /// Codex app-server has no outbound token-limit setting; enforce the call and wall-time budget instead.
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
    /// Foil sends JSON contracts, never native provider tools.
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
}

impl ModelInfo {
    /// A catalog entry can be shown even when Foil cannot use it.
    pub fn restriction(&self) -> Option<ModelRestriction> {
        super::model_restriction(self.provider, &self.id)
    }
}

#[derive(Clone)]
pub struct ModelCursor(pub(super) super::ConnectionGeneration, pub(super) String);

pub struct ModelPage {
    pub models: Vec<ModelInfo>,
    pub next: Option<ModelCursor>,
}

pub struct ModelRequest {
    pub connection: ConnectionId,
    pub model: String,
    pub text: String,
    pub output_schema: Option<Value>,
    pub max_output_tokens: u32,
}

impl ModelRequest {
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
}

pub struct ModelReply {
    pub text: String,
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
    LoginRequired,
    /// Other CLI credentials are active. Replacing them requires explicit approval.
    SharedCodexAccountInUse,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexAccountChange {
    Keep,
    /// Replace the shared CLI credential only after a separate user confirmation.
    AllowReplacement,
}

#[derive(Default)]
pub struct RegistryOptions {
    pub codex_executable: Option<PathBuf>,
    /// Project directories from which execution must never be allowed.
    pub forbidden_codex_roots: Vec<PathBuf>,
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
    #[error("another shared CLI account is active; confirm the change explicitly")]
    SharedCodexAccount,
    #[error("OS credential storage unavailable; unlock it and retry")]
    CredentialStore,
    #[error("local credential deletion failed; retry local deletion")]
    DeleteCredential,
    #[error("connection settings could not be published; retry saving")]
    SaveSettings,
    #[error("rate or usage limit reached; check provider limits before retrying")]
    RateLimited,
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
    #[error("model declined the request or did not complete its output")]
    Incomplete,
    #[error("model discovery is unavailable; enter a model ID explicitly")]
    CatalogUnavailable,
    #[error("install Codex or select its native CLI executable")]
    CodexUnavailable,
    #[error("Codex isolation is unavailable; update Codex or select another connection")]
    CodexIsolationUnavailable,
    #[error("Codex requested a disallowed tool or approval; the reply was rejected")]
    CodexToolDenied,
    #[error("login was denied or the callback could not be verified; start a new login")]
    LoginRejected,
}

/// Provider diagnostics deliberately contain no upstream error body or user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderError {
    pub provider: Option<ProviderId>,
    pub status: Option<u16>,
    pub action: Action,
}

impl ProviderError {
    pub(crate) const fn new(provider: ProviderId, action: Action) -> Self {
        Self {
            provider: Some(provider),
            status: None,
            action,
        }
    }

    pub(crate) const fn general(action: Action) -> Self {
        Self {
            provider: None,
            status: None,
            action,
        }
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
        self.action.fmt(f)
    }
}

impl std::error::Error for ProviderError {}

pub(super) const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_OUTPUT_TOKENS: u32 = 8192;
