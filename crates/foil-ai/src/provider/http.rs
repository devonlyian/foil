use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use reqwest::{
    Client, RequestBuilder, Response,
    header::{AUTHORIZATION, HeaderValue},
};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::credentials::ApiKey;

use super::{
    Action, AuthMethod, ConnectionProfile, LocalDiscovery, MAX_RESPONSE_BYTES, ModelInfo,
    ModelPricing, ModelReply, ModelRequest, ProviderError, ProviderId, Support, TimeoutLimit,
};

const ANTHROPIC_VERSION: &str = "2026-10-21";
const ROUTER_PAGE_SIZE: usize = 50;
const OPENROUTER: &str = "https://openrouter.ai/api/v1/";

mod wire;

pub(super) struct Http {
    client: Client,
    local: Client,
    #[cfg(test)]
    pub(super) endpoints: std::collections::HashMap<ProviderId, Url>,
}

impl Http {
    pub fn new() -> Result<Self, ProviderError> {
        fn client(local: bool) -> reqwest::Result<Client> {
            let builder = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(90));
            if local {
                builder.no_proxy().build()
            } else {
                builder.build()
            }
        }
        let failed = |_| ProviderError::general(Action::RuntimeUnavailable);
        Ok(Self {
            client: client(false).map_err(failed)?,
            local: client(true).map_err(failed)?,
            #[cfg(test)]
            endpoints: Default::default(),
        })
    }

    fn base(&self, profile: &ConnectionProfile) -> Result<Url, ProviderError> {
        #[cfg(test)]
        if let Some(url) = self.endpoints.get(&profile.provider) {
            return Ok(url.clone());
        }
        let p = profile.provider;
        if let Some(default) = p.default_local_url() {
            let invalid = || ProviderError::new(p, Action::InvalidProfile);
            let mut base = if profile.base_url.is_some() {
                configured_base(profile)?
            } else {
                Url::parse(default).map_err(|_| invalid())?
            };
            let api_path = if p == ProviderId::Ollama { "api" } else { "v1" };
            let has_api_path =
                base.path().trim_end_matches('/').rsplit('/').next() == Some(api_path);
            {
                let mut segments = base.path_segments_mut().map_err(|_| invalid())?;
                segments.pop_if_empty();
                if !has_api_path {
                    segments.push(api_path);
                }
                segments.push("");
            }
            return Ok(base);
        }
        match p {
            ProviderId::OpenAiCompatible => configured_base(profile),
            p => Url::parse(match p {
                ProviderId::OpenAi => "https://api.openai.com/v1/",
                ProviderId::OpenRouter => OPENROUTER,
                ProviderId::Anthropic => "https://api.anthropic.com/v1/",
                ProviderId::Gemini => "https://generativelanguage.googleapis.com/v1beta/",
                _ => {
                    return Err(ProviderError::new(p, Action::InvalidProfile));
                }
            })
            .map_err(|_| ProviderError::new(p, Action::InvalidProfile)),
        }
    }

    fn client(&self, url: &Url) -> &Client {
        if loopback(url) {
            &self.local
        } else {
            &self.client
        }
    }

    pub async fn discover_local(&self) -> Vec<LocalDiscovery> {
        async fn probe(http: &Http, provider: ProviderId) -> Option<LocalDiscovery> {
            let base_url = provider.default_local_url()?;
            let profile =
                ConnectionProfile::new(provider, provider.as_str().into(), AuthMethod::Local);
            let (models, _) = tokio::time::timeout(
                Duration::from_millis(750),
                http.models(&profile, None, None),
            )
            .await
            .ok()?
            .ok()?;
            Some(LocalDiscovery {
                provider,
                base_url,
                models,
            })
        }
        let (ollama, studio, llama) = tokio::join!(
            probe(self, ProviderId::Ollama),
            probe(self, ProviderId::LmStudio),
            probe(self, ProviderId::LlamaCpp),
        );
        [ollama, studio, llama].into_iter().flatten().collect()
    }

    pub async fn models(
        &self,
        profile: &ConnectionProfile,
        key: Option<&ApiKey>,
        cursor: Option<&str>,
    ) -> Result<(Vec<ModelInfo>, Option<String>), ProviderError> {
        let p = profile.provider;
        let invalid = || ProviderError::new(p, Action::InvalidResponse);
        let mut url = self
            .base(profile)?
            .join(if p == ProviderId::Ollama {
                "tags"
            } else {
                "models"
            })
            .map_err(|_| invalid())?;
        let offset = if p == ProviderId::OpenRouter {
            let offset = cursor
                .unwrap_or("0")
                .parse::<usize>()
                .map_err(|_| invalid())?;
            url.query_pairs_mut()
                .append_pair("offset", &offset.to_string())
                .append_pair("limit", &ROUTER_PAGE_SIZE.to_string())
                .append_pair("output_modalities", "text");
            offset
        } else {
            if let Some(cursor) = cursor {
                let name = match p {
                    ProviderId::Anthropic => "after_id",
                    ProviderId::Gemini => "pageToken",
                    _ => return Err(ProviderError::new(p, Action::InvalidRequest)),
                };
                url.query_pairs_mut().append_pair(name, cursor);
            }
            0
        };
        let local = profile.auth_method == AuthMethod::Local;
        let req = auth(p, self.client(&url).get(url), key)?;
        let data: Value = fetch(req, p).await.map_err(|mut e| {
            if p == ProviderId::OpenAiCompatible && matches!(e.status, Some(404 | 405 | 501)) {
                e.action = Action::CatalogUnavailable;
            }
            e
        })?;
        let items = data[match p {
            ProviderId::Gemini | ProviderId::Ollama => "models",
            _ => "data",
        }]
        .as_array()
        .ok_or_else(invalid)?;
        let next = match p {
            ProviderId::OpenRouter if items.len() == ROUTER_PAGE_SIZE => Some(
                offset
                    .checked_add(items.len())
                    .ok_or_else(invalid)?
                    .to_string(),
            ),
            ProviderId::Anthropic if data["has_more"].as_bool() == Some(true) => {
                Some(nonempty(&data["last_id"]).ok_or_else(invalid)?.into())
            }
            ProviderId::Gemini => nonempty(&data["nextPageToken"]).map(str::to_owned),
            _ => None,
        };
        let mut models = Vec::with_capacity(items.len());
        for item in items {
            if p == ProviderId::Gemini
                && !includes(&item["supportedGenerationMethods"], "generateContent")
            {
                continue;
            }
            let id = match p {
                ProviderId::Gemini => {
                    nonempty(&item["name"]).and_then(|name| name.strip_prefix("models/"))
                }
                ProviderId::Ollama => nonempty(&item["model"]).or_else(|| nonempty(&item["name"])),
                _ => nonempty(&item["id"]),
            }
            .filter(|id| super::valid_model_id(id))
            .ok_or_else(invalid)?;
            if p == ProviderId::Ollama && !local_ollama_model(item, id) {
                continue;
            }
            let name = match p {
                ProviderId::OpenRouter | ProviderId::Ollama => "name",
                ProviderId::Anthropic => "display_name",
                ProviderId::Gemini => "displayName",
                _ => "id",
            };
            let seed = bundled(p).iter().find(|seed| seed.id == id);
            let text = item
                .pointer("/architecture/output_modalities")
                .filter(|modalities| modalities.is_array())
                .is_none_or(|modalities| includes(modalities, "text"));
            let (structured_output, native_tools) = match p {
                ProviderId::OpenRouter if item["supported_parameters"].is_array() => (
                    support(includes(
                        &item["supported_parameters"],
                        "structured_outputs",
                    )),
                    support(includes(&item["supported_parameters"], "tools")),
                ),
                ProviderId::Anthropic => (
                    item.pointer("/capabilities/structured_outputs/supported")
                        .and_then(Value::as_bool)
                        .map_or(Support::Unknown, support),
                    Support::Supported,
                ),
                _ => (Support::Unknown, Support::Unknown),
            };
            let (max_input_tokens, max_output_tokens) = match p {
                ProviderId::OpenRouter => (
                    item["context_length"].as_u64(),
                    item.pointer("/top_provider/max_completion_tokens")
                        .and_then(Value::as_u64),
                ),
                ProviderId::Anthropic => (
                    item["max_input_tokens"].as_u64(),
                    item["max_tokens"].as_u64(),
                ),
                ProviderId::Gemini => (
                    item["inputTokenLimit"].as_u64(),
                    item["outputTokenLimit"].as_u64(),
                ),
                _ => (None, None),
            };
            models.push(ModelInfo {
                provider: p,
                id: id.into(),
                display_name: nonempty(&item[name])
                    .filter(|name| *name != id)
                    .or_else(|| seed.map(|seed| seed.name))
                    .unwrap_or(id)
                    .into(),
                structured_output: known(structured_output, seed.map(|seed| seed.structured)),
                native_tools: if !text || super::model_restriction(p, id).is_some() {
                    Support::Unsupported
                } else {
                    known(native_tools, seed.map(|seed| seed.tools))
                },
                pricing: router_pricing(p, item),
                max_input_tokens,
                max_output_tokens,
                local,
                is_default: seed.is_some_and(|seed| seed.default),
            });
        }
        if let Some(key) = key {
            let key = key.expose();
            if next
                .as_deref()
                .is_some_and(|cursor| reflects_key(cursor, key))
                || models.iter().any(|model| {
                    reflects_key(&model.id, key) || reflects_key(&model.display_name, key)
                })
            {
                return Err(invalid());
            }
        }
        Ok((models, next))
    }

    pub async fn ollama_tool_support(
        &self,
        profile: &ConnectionProfile,
        model: &str,
    ) -> Result<Support, ProviderError> {
        let p = ProviderId::Ollama;
        let url = self
            .base(profile)?
            .join("show")
            .map_err(|_| ProviderError::new(p, Action::InvalidProfile))?;
        let details: Value =
            fetch(self.client(&url).post(url).json(&json!({"model":model})), p).await?;
        if !local_ollama_model(&details, model) {
            return Err(ProviderError::new(p, Action::InvalidRequest));
        }
        Ok(if details["capabilities"].is_array() {
            support(includes(&details["capabilities"], "tools"))
        } else {
            Support::Unknown
        })
    }

    pub async fn verify_router_key(
        &self,
        profile: &ConnectionProfile,
        key: &ApiKey,
    ) -> Result<(), ProviderError> {
        let p = ProviderId::OpenRouter;
        let url = self
            .base(profile)?
            .join("key")
            .map_err(|_| ProviderError::new(p, Action::InvalidProfile))?;
        let value: Value = fetch(auth(p, self.client(&url).get(url), Some(key))?, p).await?;
        if !value["data"].is_object() {
            return Err(ProviderError::new(p, Action::InvalidResponse));
        }
        Ok(())
    }

    pub async fn complete(
        &self,
        profile: &ConnectionProfile,
        key: Option<&ApiKey>,
        request: ModelRequest,
        structured_support: Support,
    ) -> Result<ModelReply, ProviderError> {
        let p = profile.provider;
        if p == ProviderId::Ollama {
            // Never trust a manually-entered name or an earlier cached list to establish locality.
            let (models, _) = self.models(profile, None, None).await?;
            if !models.iter().any(|m| m.id == request.model) {
                return Err(ProviderError::new(p, Action::InvalidRequest));
            }
            if request.has_tools()
                && self.ollama_tool_support(profile, &request.model).await? == Support::Unsupported
            {
                return Err(ProviderError::new(p, Action::ToolsUnsupported));
            }
        }
        let base = self.base(profile)?;
        let (endpoint, body) = wire::encode(p, &request, structured_support)?;
        let url = match endpoint {
            wire::Endpoint::Fixed(path) => base
                .join(path)
                .map_err(|_| ProviderError::new(p, Action::InvalidProfile))?,
            wire::Endpoint::Gemini(model) => {
                let mut url = base;
                url.path_segments_mut()
                    .map_err(|_| ProviderError::new(p, Action::InvalidProfile))?
                    .pop_if_empty()
                    .push("models")
                    .push(&format!("{model}:generateContent"));
                url
            }
        };
        let (UniqueJson(data), status) =
            fetch_with_status(auth(p, self.client(&url).post(url), key)?.json(&body), p).await?;
        if key.is_some_and(|key| json_reflects_key(&data, key.expose())) {
            return Err(ProviderError::new(p, Action::InvalidResponse)
                .with_status(status)
                .with_expectation(None, "response echoed credential material"));
        }
        wire::decode(p, &data, &request)
            .map_err(|error| error.with_status(status).with_upstream(&data))
    }

    pub async fn exchange(&self, code: &str, verifier: &str) -> Result<ApiKey, ProviderError> {
        #[derive(Serialize)]
        struct Exchange<'a> {
            code: &'a str,
            code_verifier: &'a str,
            code_challenge_method: &'static str,
        }
        #[derive(serde::Deserialize)]
        struct Reply {
            key: String,
        }
        let p = ProviderId::OpenRouter;
        let base = {
            #[cfg(test)]
            let test = self.endpoints.get(&p).cloned();
            #[cfg(not(test))]
            let test: Option<Url> = None;
            test.map_or_else(|| Url::parse(OPENROUTER), Ok)
                .map_err(|_| ProviderError::new(p, Action::InvalidProfile))?
        };
        let url = base
            .join("auth/keys")
            .map_err(|_| ProviderError::new(p, Action::InvalidProfile))?;
        let reply: Reply = fetch(
            self.client(&url).post(url).json(&Exchange {
                code,
                code_verifier: verifier,
                code_challenge_method: "S256",
            }),
            p,
        )
        .await?;
        let key = ApiKey::new(reply.key);
        if key.expose().trim().is_empty() {
            return Err(ProviderError::new(p, Action::InvalidResponse));
        }
        Ok(key)
    }
}

pub(super) fn configured_base(profile: &ConnectionProfile) -> Result<Url, ProviderError> {
    let invalid = || ProviderError::new(profile.provider, Action::InvalidProfile);
    let raw = profile.base_url.as_deref().ok_or_else(invalid)?;
    let mut url = Url::parse(raw).map_err(|_| invalid())?;
    let authority = raw
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default());
    if authority.is_none_or(|a| a.contains('@') || a.contains('\\'))
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    match profile.auth_method {
        AuthMethod::ApiKey if url.scheme() == "https" => {}
        AuthMethod::Local if matches!(url.scheme(), "http" | "https") && numeric_loopback(&url) => {
            // Require an actual IP literal before normalization (URL accepts forms like 127.1).
            let authority = authority.ok_or_else(invalid)?;
            let host = if let Some(bracketed) = authority.strip_prefix('[') {
                bracketed.split_once(']').map(|(host, _)| host)
            } else {
                authority.split(':').next()
            };
            if !host
                .and_then(|host| host.parse::<IpAddr>().ok())
                .is_some_and(|ip| ip.is_loopback())
            {
                return Err(invalid());
            }
        }
        _ => return Err(invalid()),
    }
    if !url.path().ends_with('/') {
        url.path_segments_mut().map_err(|_| invalid())?.push("");
    }
    Ok(url)
}

fn reflects_key(value: &str, key: &str) -> bool {
    // A short shared password can overlap ordinary text; only reject its literal echo.
    value.trim() == key || key.len() >= 16 && value.contains(key)
}

fn json_reflects_key(value: &Value, key: &str) -> bool {
    match value {
        Value::String(value) => reflects_key(value, key),
        Value::Object(object) => object
            .iter()
            .any(|(name, value)| reflects_key(name, key) || json_reflects_key(value, key)),
        Value::Array(values) => values.iter().any(|value| json_reflects_key(value, key)),
        _ => false,
    }
}

fn loopback(url: &Url) -> bool {
    numeric_loopback(url) || matches!(url.host_str(), Some("localhost" | "localhost."))
}

fn numeric_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        _ => false,
    }
}

fn auth(
    p: ProviderId,
    mut request: RequestBuilder,
    key: Option<&ApiKey>,
) -> Result<RequestBuilder, ProviderError> {
    if p == ProviderId::Anthropic {
        request = request.header("anthropic-version", ANTHROPIC_VERSION);
    }
    if let Some(key) = key {
        let raw = key.expose();
        if raw.is_empty() {
            return Err(ProviderError::new(p, Action::Reconnect));
        }
        let (value, name) = match p {
            ProviderId::Anthropic => (HeaderValue::from_str(raw), "x-api-key"),
            ProviderId::Gemini => (HeaderValue::from_str(raw), "x-goog-api-key"),
            _ => (
                HeaderValue::from_str(&Zeroizing::new(format!("Bearer {raw}"))),
                AUTHORIZATION.as_str(),
            ),
        };
        let mut value = value.map_err(|_| ProviderError::new(p, Action::Reconnect))?;
        value.set_sensitive(true);
        request = request.header(name, value);
    }
    Ok(request)
}

async fn fetch<T: DeserializeOwned>(
    req: RequestBuilder,
    provider: ProviderId,
) -> Result<T, ProviderError> {
    fetch_with_status(req, provider)
        .await
        .map(|(value, _)| value)
}

async fn fetch_with_status<T: DeserializeOwned>(
    req: RequestBuilder,
    provider: ProviderId,
) -> Result<(T, u16), ProviderError> {
    let started = Instant::now();
    let response = req
        .send()
        .await
        .map_err(|error| transport_error(provider, error, started.elapsed()))?;
    let status = response.status();
    if !status.is_success() {
        let action = match status.as_u16() {
            401 | 403 => Action::Reconnect,
            429 => Action::RateLimited,
            _ => Action::Retry,
        };
        let error = ProviderError::new(provider, action).with_status(status.as_u16());
        return Err(
            match read_json_response::<Value>(response, provider).await {
                Ok(body) => error.with_upstream(&body),
                Err(_) => error,
            },
        );
    }
    Ok((
        read_json_since(response, provider, started, |_| {}).await?,
        status.as_u16(),
    ))
}

pub(super) async fn read_json_response<T: DeserializeOwned>(
    response: Response,
    provider: ProviderId,
) -> Result<T, ProviderError> {
    read_json_observed(response, provider, |_| {}).await
}

pub(super) async fn read_json_observed<T: DeserializeOwned>(
    response: Response,
    provider: ProviderId,
    received: impl FnMut(usize),
) -> Result<T, ProviderError> {
    read_json_since(response, provider, Instant::now(), received).await
}

async fn read_json_since<T: DeserializeOwned>(
    mut response: Response,
    provider: ProviderId,
    started: Instant,
    mut received: impl FnMut(usize),
) -> Result<T, ProviderError> {
    let status = response.status().as_u16();
    let too_large = || ProviderError::new(provider, Action::ResponseTooLarge).with_status(status);
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| transport_error(provider, error, started.elapsed()).with_status(status))?
    {
        received(chunk.len());
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| {
        ProviderError::new(provider, Action::InvalidResponse)
            .with_status(status)
            .with_expectation(None, "response body did not decode as provider JSON")
    })
}

pub(super) fn transport_error(
    provider: ProviderId,
    error: reqwest::Error,
    elapsed: Duration,
) -> ProviderError {
    if !error.is_timeout() {
        return ProviderError::new(provider, Action::Retry);
    }
    let limit = if error.is_connect() {
        TimeoutLimit::Connect
    } else {
        TimeoutLimit::HttpRequest
    };
    ProviderError::timeout(provider, limit, elapsed, None)
}

/// Reject duplicate object keys before object-valued tool arguments can be
/// converted to text; serde_json::Value alone silently keeps the last key.
struct UniqueJson(Value);

impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Unique;
        impl<'de> Visitor<'de> for Unique {
            type Value = UniqueJson;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON with unique object keys")
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueJson(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(UniqueJson(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some((key, UniqueJson(value))) = map.next_entry::<String, UniqueJson>()? {
                    if values.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate JSON object key"));
                    }
                }
                Ok(UniqueJson(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(Unique)
    }
}

pub(super) fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn local_ollama_model(entry: &Value, id: &str) -> bool {
    fn unset(v: &Value) -> bool {
        v.is_null() || v.as_str() == Some("")
    }
    unset(&entry["remote_host"])
        && unset(&entry["remote_model"])
        && !id.ends_with(":cloud")
        && !id.ends_with("-cloud")
        && !id.contains("-cloud:")
}

fn includes(array: &Value, text: &str) -> bool {
    array
        .as_array()
        .is_some_and(|items| items.iter().any(|v| v.as_str() == Some(text)))
}

fn support(yes: bool) -> Support {
    if yes {
        Support::Supported
    } else {
        Support::Unsupported
    }
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
}

#[derive(Clone, Copy)]
struct Seed {
    id: &'static str,
    name: &'static str,
    structured: Support,
    tools: Support,
    default: bool,
}

const fn text_model(id: &'static str, name: &'static str) -> Seed {
    Seed {
        id,
        name,
        structured: Support::Supported,
        tools: Support::Supported,
        default: true,
    }
}

const fn bundled(p: ProviderId) -> &'static [Seed] {
    const OPENAI: &[Seed] = &[
        text_model("gpt-6.3-astra", "GPT-6.3 Astra"),
        Seed {
            id: "text-embedding-3-small",
            name: "Text Embedding 3 Small",
            structured: Support::Unsupported,
            tools: Support::Unsupported,
            default: false,
        },
    ];
    const ROUTER: &[Seed] = &[text_model(
        "google/gemini-3-flash-preview",
        "Gemini 3 Flash Preview",
    )];
    const ANTHROPIC: &[Seed] = &[text_model("claude-sonnet-5", "Claude Sonnet 5")];
    const GEMINI: &[Seed] = &[text_model("gemini-3.6-flash", "Gemini 3.6 Flash")];
    match p {
        ProviderId::OpenAi => OPENAI,
        ProviderId::OpenRouter => ROUTER,
        ProviderId::Anthropic => ANTHROPIC,
        ProviderId::Gemini => GEMINI,
        // Local installations and arbitrary compatibility endpoints have no preselected models.
        _ => &[],
    }
}

pub(super) fn bundled_models(p: ProviderId) -> Vec<ModelInfo> {
    bundled(p)
        .iter()
        .map(|seed| ModelInfo {
            provider: p,
            id: seed.id.into(),
            display_name: seed.name.into(),
            structured_output: seed.structured,
            native_tools: seed.tools,
            pricing: None,
            max_input_tokens: None,
            max_output_tokens: None,
            local: false,
            is_default: seed.default,
        })
        .collect()
}

fn known(live: Support, bundled: Option<Support>) -> Support {
    if live == Support::Unknown {
        bundled.unwrap_or(live)
    } else {
        live
    }
}

fn router_pricing(p: ProviderId, item: &Value) -> Option<ModelPricing> {
    if p != ProviderId::OpenRouter {
        return None;
    }
    let price = &item["pricing"];
    // Do not imply a token-only upper bound when this route also charges per request.
    if !price["request"].is_null() && number(&price["request"]) != Some(0.0) {
        return None;
    }
    Some(ModelPricing {
        input_usd_per_token: number(&price["prompt"])?,
        output_usd_per_token: number(&price["completion"])?,
    })
}
