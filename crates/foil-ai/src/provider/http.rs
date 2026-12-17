use std::{net::IpAddr, time::Duration};

use reqwest::{
    Client, RequestBuilder,
    header::{AUTHORIZATION, HeaderValue},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::credentials::ApiKey;

use super::{
    Action, AuthMethod, ConnectionProfile, FinishReason, MAX_RESPONSE_BYTES, ModelInfo,
    ModelPricing, ModelReply, ModelRequest, ProviderError, ProviderId, Support, Usage,
};

const ANTHROPIC_VERSION: &str = "2026-10-21";
const ROUTER_PAGE_SIZE: usize = 50;
const OPENROUTER: &str = "https://openrouter.ai/api/v1/";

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
        match profile.provider {
            ProviderId::OpenAiCompatible => compatible_base(profile),
            p => Url::parse(match p {
                ProviderId::OpenAi => "https://api.openai.com/v1/",
                ProviderId::OpenRouter => OPENROUTER,
                ProviderId::Anthropic => "https://api.anthropic.com/v1/",
                ProviderId::Gemini => "https://generativelanguage.googleapis.com/v1beta/",
                ProviderId::Ollama => "http://127.0.0.1:11434/api/",
                ProviderId::Codex | ProviderId::OpenAiCompatible => {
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
        let local = p == ProviderId::Ollama || p == ProviderId::OpenAiCompatible && loopback(&url);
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
                    Support::Unknown,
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
                display_name: nonempty(&item[name]).unwrap_or(id).into(),
                structured_output,
                native_tools,
                pricing: router_pricing(p, item),
                max_input_tokens,
                max_output_tokens,
                local,
                is_default: false,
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
    ) -> Result<ModelReply, ProviderError> {
        let p = profile.provider;
        if p == ProviderId::Ollama {
            // Never trust a manually-entered name or an earlier cached list to establish locality.
            let (models, _) = self.models(profile, None, None).await?;
            if !models.iter().any(|m| m.id == request.model) {
                return Err(ProviderError::new(p, Action::InvalidRequest));
            }
        }
        let base = self.base(profile)?;
        let structured = request.output_schema.is_some();
        let (endpoint, body) = encode(p, request)?;
        let url = match endpoint {
            Endpoint::Fixed(path) => base
                .join(path)
                .map_err(|_| ProviderError::new(p, Action::InvalidProfile))?,
            Endpoint::Gemini(model) => {
                let mut url = base;
                url.path_segments_mut()
                    .map_err(|_| ProviderError::new(p, Action::InvalidProfile))?
                    .pop_if_empty()
                    .push("models")
                    .push(&format!("{model}:generateContent"));
                url
            }
        };
        let data = fetch(auth(p, self.client(&url).post(url), key)?.json(&body), p).await?;
        let reply = decode(p, &data, structured)?;
        if key.is_some_and(|key| reflects_key(&reply.text, key.expose())) {
            return Err(ProviderError::new(p, Action::InvalidResponse));
        }
        Ok(reply)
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

pub(super) fn compatible_base(profile: &ConnectionProfile) -> Result<Url, ProviderError> {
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
            // Reject alternative textual IP spellings that URL parsing silently normalizes.
            let host = url.host_str().ok_or_else(invalid)?;
            let authority = authority.ok_or_else(invalid)?;
            if authority != host
                && !authority
                    .strip_prefix(host)
                    .is_some_and(|tail| tail.starts_with(':'))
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
    let transport = |error: reqwest::Error| {
        ProviderError::new(
            provider,
            if error.is_timeout() {
                Action::TimedOut
            } else {
                Action::Retry
            },
        )
    };
    let mut response = req.send().await.map_err(transport)?;
    let status = response.status();
    if !status.is_success() {
        let action = match status.as_u16() {
            401 | 403 => Action::Reconnect,
            429 => Action::RateLimited,
            _ => Action::Retry,
        };
        return Err(ProviderError {
            provider: Some(provider),
            status: Some(status.as_u16()),
            action,
        });
    }
    let too_large = || ProviderError::new(provider, Action::ResponseTooLarge);
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ProviderError::new(provider, Action::InvalidResponse))
}

enum Endpoint {
    Fixed(&'static str),
    Gemini(String),
}

fn encode(p: ProviderId, request: ModelRequest) -> Result<(Endpoint, Value), ProviderError> {
    let ModelRequest {
        model,
        text,
        output_schema,
        max_output_tokens: limit,
        ..
    } = request;
    let (path, body) = match p {
        ProviderId::OpenAi => {
            let mut body = json!({"model":model,"input":text,"store":false,"max_output_tokens":limit,"stream":false});
            if let Some(schema) = output_schema {
                body["text"] = json!({"format":{"type":"json_schema","name":"foil_reply","strict":true,"schema":schema}});
            }
            ("responses", body)
        }
        ProviderId::OpenRouter | ProviderId::OpenAiCompatible => {
            let mut body = json!({"model":model,"messages":[{"role":"user","content":text}],"max_completion_tokens":limit,"stream":false});
            if p == ProviderId::OpenRouter {
                body["provider"] =
                    json!({"allow_fallbacks":false,"require_parameters":output_schema.is_some()});
            }
            if let Some(schema) = output_schema {
                body["response_format"] = json!({"type":"json_schema","json_schema":{"name":"foil_reply","strict":true,"schema":schema}});
            }
            ("chat/completions", body)
        }
        ProviderId::Anthropic => {
            let mut body = json!({"model":model,"max_tokens":limit,"messages":[{"role":"user","content":text}],"stream":false});
            if let Some(schema) = output_schema {
                body["output_config"] = json!({"format":{"type":"json_schema","schema":schema}});
            }
            ("messages", body)
        }
        ProviderId::Gemini => {
            let model = model.strip_prefix("models/").unwrap_or(&model);
            if model.is_empty()
                || !model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return Err(ProviderError::new(p, Action::InvalidRequest));
            }
            let mut body = json!({"contents":[{"role":"user","parts":[{"text":text}]}],"generationConfig":{"maxOutputTokens":limit}});
            if let Some(schema) = output_schema {
                body["generationConfig"]["responseMimeType"] = json!("application/json");
                body["generationConfig"]["responseJsonSchema"] = schema;
            }
            return Ok((Endpoint::Gemini(model.into()), body));
        }
        ProviderId::Ollama => {
            let mut body = json!({"model":model,"messages":[{"role":"user","content":text}],"stream":false,"options":{"num_predict":limit}});
            if let Some(schema) = output_schema {
                body["format"] = schema;
            }
            ("chat", body)
        }
        ProviderId::Codex => return Err(ProviderError::new(p, Action::InvalidProfile)),
    };
    Ok((Endpoint::Fixed(path), body))
}

fn decode(p: ProviderId, data: &Value, structured: bool) -> Result<ModelReply, ProviderError> {
    let invalid = || ProviderError::new(p, Action::InvalidResponse);
    let incomplete = || ProviderError::new(p, Action::Incomplete);
    let usage = &data["usage"];
    let mut text = String::new();
    let (input_tokens, output_tokens, cost_usd) = match p {
        ProviderId::OpenAi => {
            finish(p, &data["status"], &["completed"])?;
            for item in data["output"].as_array().ok_or_else(invalid)? {
                match item["type"].as_str() {
                    Some("reasoning") => continue,
                    Some("message") => {}
                    _ => return Err(invalid()),
                }
                for part in item["content"].as_array().ok_or_else(invalid)? {
                    match part["type"].as_str() {
                        Some("output_text") => {
                            text.push_str(part["text"].as_str().ok_or_else(invalid)?)
                        }
                        Some("refusal") => return Err(incomplete()),
                        _ => return Err(invalid()),
                    }
                }
            }
            (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
                None,
            )
        }
        ProviderId::OpenRouter | ProviderId::OpenAiCompatible => {
            let choice = &data["choices"][0];
            finish(p, &choice["finish_reason"], &["stop"])?;
            let message = &choice["message"];
            if !message["refusal"].is_null()
                || !message["tool_calls"].is_null()
                    && message["tool_calls"]
                        .as_array()
                        .is_none_or(|calls| !calls.is_empty())
                || !message["function_call"].is_null()
            {
                return Err(incomplete());
            }
            text.push_str(message["content"].as_str().ok_or_else(invalid)?);
            (
                usage["prompt_tokens"].as_u64(),
                usage["completion_tokens"].as_u64(),
                number(&usage["cost"]),
            )
        }
        ProviderId::Anthropic => {
            finish(p, &data["stop_reason"], &["end_turn", "stop_sequence"])?;
            for part in data["content"].as_array().ok_or_else(invalid)? {
                match part["type"].as_str() {
                    Some("text") => text.push_str(part["text"].as_str().ok_or_else(invalid)?),
                    Some("thinking" | "redacted_thinking") => {}
                    _ => return Err(invalid()),
                }
            }
            (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
                None,
            )
        }
        ProviderId::Gemini => {
            if !data["promptFeedback"]["blockReason"].is_null() {
                return Err(incomplete());
            }
            let candidate = &data["candidates"][0];
            finish(p, &candidate["finishReason"], &["STOP"])?;
            for part in candidate["content"]["parts"]
                .as_array()
                .ok_or_else(invalid)?
            {
                if part["thought"].as_bool() == Some(true) {
                    continue;
                }
                text.push_str(part["text"].as_str().ok_or_else(invalid)?);
            }
            let usage = &data["usageMetadata"];
            (
                usage["promptTokenCount"].as_u64(),
                usage["candidatesTokenCount"].as_u64(),
                None,
            )
        }
        ProviderId::Ollama => {
            if data["done"].as_bool() != Some(true) {
                return Err(incomplete());
            }
            finish(p, &data["done_reason"], &["stop"])?;
            if !data["remote_model"].is_null() || !data["remote_host"].is_null() {
                return Err(invalid());
            }
            text.push_str(data["message"]["content"].as_str().ok_or_else(invalid)?);
            (
                data["prompt_eval_count"].as_u64(),
                data["eval_count"].as_u64(),
                None,
            )
        }
        ProviderId::Codex => return Err(invalid()),
    };
    reply(
        p,
        text,
        Usage {
            input_tokens,
            output_tokens,
            cost_usd,
        },
        structured,
    )
}

pub(super) fn reply(
    p: ProviderId,
    text: String,
    usage: Usage,
    structured: bool,
) -> Result<ModelReply, ProviderError> {
    if text.trim().is_empty()
        || structured && !serde_json::from_str::<Value>(&text).is_ok_and(|value| value.is_object())
    {
        return Err(ProviderError::new(p, Action::InvalidResponse));
    }
    Ok(ModelReply {
        text,
        usage,
        finish_reason: FinishReason::Completed,
    })
}

fn finish(p: ProviderId, value: &Value, accepted: &[&str]) -> Result<(), ProviderError> {
    match value.as_str() {
        Some(value) if accepted.contains(&value) => Ok(()),
        Some(_) => Err(ProviderError::new(p, Action::Incomplete)),
        None => Err(ProviderError::new(p, Action::InvalidResponse)),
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
