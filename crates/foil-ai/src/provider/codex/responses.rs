use std::collections::{BTreeMap, HashSet};

use reqwest::{Response, header::CONTENT_TYPE};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::provider::{
    FinishReason, ModelMessage, ModelReply, ModelRequest, ProviderReplay, ToolCall, ToolChoice,
    Usage,
};

use super::{
    Action, MAX_RESPONSE_BYTES, P, ProviderError, error, failure_action, invalid, transport,
};

const MAX_CALLS: usize = 1024;
const MAX_ITEMS: usize = 4096;

pub(super) struct Body {
    pub value: Value,
    pub session: String,
}

pub(super) fn encode(request: &ModelRequest) -> Body {
    let mut input = Vec::new();
    // Pi's SSE transport uses a leading developer item rather than top-level
    // instructions, which GPT-6.2+ appends after input and defeats prefix caching.
    if !request.instructions.is_empty() {
        input.push(json!({"role": "developer", "content": request.instructions}));
    }
    let connection = request.connection.to_string();
    let mut session = None;
    for message in &request.messages {
        match message {
            ModelMessage::User { text } => {
                input.push(json!({"role":"user", "content":[{"type":"input_text", "text":text}]}))
            }
            ModelMessage::Assistant {
                text,
                tool_calls,
                replay,
            } => {
                let replay = replay
                    .as_ref()
                    .and_then(|replay| replay.for_provider(P))
                    .filter(|replay| {
                        replay["connection"] == connection && replay["model"] == request.model
                    });
                if let Some(replay) = replay
                    && let Some(items) = replay["items"].as_array()
                    && let Some(key) = replay["session"].as_str()
                    && matches_reply(items, text, tool_calls)
                {
                    session = Some(key);
                    input.extend(items.iter().cloned());
                    continue;
                }
                if !text.is_empty() {
                    input.push(text_item(text));
                }
                input.extend(tool_calls.iter().map(|call| {
                    json!({
                        "type":"function_call", "call_id":call.id, "name":call.name,
                        "arguments":call.arguments_json, "status":"completed"
                    })
                }));
            }
            ModelMessage::ToolResult {
                call_id,
                output_json,
            } => input.push(json!({
                "type":"function_call_output", "call_id":call_id, "output":output_json
            })),
        }
    }
    let session = session.map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
    let mut body = json!({
        "model":request.model, "store":false, "stream":true, "input":input,
        "text":{"verbosity":"low"}, "include":["reasoning.encrypted_content"],
        "prompt_cache_key":session, "tool_choice":request.tool_choice.as_str(),
        "parallel_tool_calls":true, "reasoning":{"effort":"low"}
    });
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(request.tools.iter().map(|tool| json!({
            "type":"function", "name":tool.name, "description":tool.description, "parameters":tool.parameters
        })).collect());
    }
    Body {
        value: body,
        session,
    }
}

fn matches_reply(items: &[Value], mut text: &str, mut calls: &[ToolCall]) -> bool {
    for item in items {
        match item["type"].as_str() {
            Some("message") => {
                let Some(parts) = item["content"].as_array() else {
                    return false;
                };
                for part in parts {
                    let Some(tail) = part["text"]
                        .as_str()
                        .and_then(|part| text.strip_prefix(part))
                    else {
                        return false;
                    };
                    text = tail;
                }
            }
            Some("function_call") => {
                let Some((call, rest)) = calls.split_first() else {
                    return false;
                };
                if item["call_id"] != call.id
                    || item["name"] != call.name
                    || item["arguments"] != call.arguments_json
                {
                    return false;
                }
                calls = rest;
            }
            Some("reasoning") => {}
            _ => return false,
        }
    }
    text.is_empty() && calls.is_empty()
}

fn text_item(text: &str) -> Value {
    json!({"type":"message", "role":"assistant", "status":"completed", "content":[
        {"type":"output_text", "text":text, "annotations":[]}
    ]})
}

pub(super) async fn read(
    mut response: Response,
    request: ModelRequest,
    session: String,
) -> Result<ModelReply, ProviderError> {
    let sse = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"));
    if !sse {
        let body: Value = super::read_json(response).await?;
        return Err(error(
            failure_action(&body).unwrap_or(Action::InvalidResponse),
        ));
    }
    let mut decoder = Decoder::default();
    let mut output = Output::default();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        for &byte in &chunk {
            if let Some(event) = decoder.byte(byte)?
                && let Some(terminal) = output.event(event)?
            {
                return output.finish(terminal, request, session);
            }
        }
    }
    Err(invalid())
}

#[derive(Default)]
struct Decoder {
    line: Zeroizing<Vec<u8>>,
    data: Zeroizing<Vec<u8>>,
    size: usize,
    cr: bool,
}

impl Decoder {
    fn byte(&mut self, byte: u8) -> Result<Option<Value>, ProviderError> {
        if std::mem::replace(&mut self.cr, byte == b'\r') && byte == b'\n' {
            return Ok(None);
        }
        self.size += 1;
        if self.size > MAX_RESPONSE_BYTES {
            return Err(error(Action::ResponseTooLarge));
        }
        if byte != b'\r' && byte != b'\n' {
            self.line.push(byte);
            return Ok(None);
        }
        if self.line.is_empty() {
            self.size = 0;
            if self.data.is_empty() {
                return Ok(None);
            }
            let event = if self.data.as_slice() == b"[DONE]\n" {
                // This marker cannot substitute for a verified terminal Responses event.
                Err(invalid())
            } else {
                serde_json::from_slice(&self.data)
                    .map(Some)
                    .map_err(|_| invalid())
            };
            self.data.clear();
            return event;
        }
        if let Some(data) = self.line.strip_prefix(b"data:") {
            self.data
                .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
            self.data.push(b'\n');
        }
        self.line.clear();
        Ok(None)
    }
}

#[derive(Default)]
struct Output {
    items: BTreeMap<usize, Item>,
    retained: usize,
}

#[derive(Default)]
struct Item {
    item: Option<Value>,
    done: bool,
    parts: BTreeMap<usize, String>,
    arguments: String,
    arguments_done: bool,
}

impl Output {
    fn item(&mut self, event: &Value, retained: usize) -> Result<&mut Item, ProviderError> {
        let index = index(event, "output_index")?;
        self.retain(retained)?;
        let item = self.items.entry(index).or_default();
        if item.done {
            return Err(invalid());
        }
        Ok(item)
    }

    fn retain(&mut self, bytes: usize) -> Result<(), ProviderError> {
        self.retained = self.retained.saturating_add(bytes);
        if self.retained > MAX_RESPONSE_BYTES * 3 {
            return Err(error(Action::ResponseTooLarge));
        }
        Ok(())
    }

    fn event(&mut self, mut event: Value) -> Result<Option<Value>, ProviderError> {
        match event["type"].as_str() {
            Some("response.output_item.added" | "response.output_item.done") => {
                let done = event["type"] == "response.output_item.done";
                let item = event["item"].take();
                let kind = item["type"].as_str();
                if !matches!(kind, Some("message" | "reasoning" | "function_call")) {
                    return Err(invalid());
                }
                let slot = self.item(&event, value_bytes(&item))?;
                if let Some(prior) = &slot.item
                    && (!done
                        || prior["type"] != item["type"]
                        || (prior.get("id").is_some() && prior["id"] != item["id"]))
                {
                    return Err(invalid());
                }
                slot.item = Some(item);
                slot.done = done;
            }
            Some("response.output_text.delta" | "response.output_text.done") => {
                let done = event["type"] == "response.output_text.done";
                let text = event[if done { "text" } else { "delta" }]
                    .as_str()
                    .ok_or_else(invalid)?;
                let part = index(&event, "content_index")?;
                let slot = self.item(&event, text.len())?;
                let part = slot.parts.entry(part).or_default();
                if done {
                    part.clear();
                }
                part.push_str(text);
            }
            Some(
                "response.function_call_arguments.delta" | "response.function_call_arguments.done",
            ) => {
                let done = event["type"] == "response.function_call_arguments.done";
                let arguments = event[if done { "arguments" } else { "delta" }]
                    .as_str()
                    .ok_or_else(invalid)?;
                let item = self.item(&event, arguments.len())?;
                if item.arguments_done
                    || item.item.as_ref().is_some_and(|item| {
                        item["type"] != "function_call"
                            || (event.get("item_id").is_some() && item["id"] != event["item_id"])
                    })
                {
                    return Err(invalid());
                }
                if done {
                    item.arguments.clear();
                    item.arguments_done = true;
                }
                item.arguments.push_str(arguments);
            }
            Some("response.refusal.delta" | "response.refusal.done") => {
                return Err(error(Action::Incomplete));
            }
            Some("response.completed" | "response.done") => {
                let terminal = event["response"].take();
                if !terminal.is_object() {
                    return Err(invalid());
                }
                if terminal
                    .get("status")
                    .is_some_and(|status| status != "completed")
                {
                    return Err(error(
                        failure_action(&terminal).unwrap_or(Action::Incomplete),
                    ));
                }
                return Ok(Some(terminal));
            }
            Some("response.incomplete" | "response.failed" | "response.cancelled" | "error") => {
                let fallback = if event["type"] == "response.failed" || event["type"] == "error" {
                    Action::Retry
                } else {
                    Action::Incomplete
                };
                return Err(error(
                    failure_action(&event["response"])
                        .or_else(|| failure_action(&event))
                        .unwrap_or(fallback),
                ));
            }
            Some(_) => {}
            None => return Err(invalid()),
        }
        Ok(None)
    }

    fn finish(
        mut self,
        mut terminal: Value,
        request: ModelRequest,
        session: String,
    ) -> Result<ModelReply, ProviderError> {
        let usage = Usage {
            input_tokens: terminal["usage"]["input_tokens"].as_u64(),
            output_tokens: terminal["usage"]["output_tokens"].as_u64(),
            cost_usd: None,
        };
        if let Some(items) = terminal.get_mut("output").map(Value::take) {
            let Value::Array(items) = items else {
                return Err(invalid());
            };
            if items.len() > MAX_ITEMS {
                return Err(error(Action::ResponseTooLarge));
            }
            for (index, mut item) in items.into_iter().enumerate() {
                let slot = self.items.entry(index).or_default();
                if let Some(prior) = &slot.item {
                    if prior["type"] != item["type"]
                        || (prior.get("id").is_some() && prior["id"] != item["id"])
                    {
                        return Err(invalid());
                    }
                    if item["type"] == "reasoning"
                        && item["encrypted_content"].is_null()
                        && let Some(encrypted) = prior.get("encrypted_content")
                    {
                        item["encrypted_content"] = encrypted.clone();
                    }
                }
                slot.item = Some(item);
                slot.done = true;
            }
        }
        let mut items = Vec::with_capacity(self.items.len());
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut ids = HashSet::new();
        for (_, slot) in self.items {
            let mut item = match slot.item {
                Some(item) => item,
                None if !slot.parts.is_empty() => {
                    json!({"type":"message","role":"assistant","status":"completed"})
                }
                None => return Err(invalid()),
            };
            match item["type"].as_str() {
                Some("message") => {
                    if item["content"].as_array().is_none_or(Vec::is_empty)
                        && !slot.parts.is_empty()
                    {
                        item["content"] = json!(
                            slot.parts
                                .into_values()
                                .map(|text| {
                                    json!({"type":"output_text", "text":text, "annotations":[]})
                                })
                                .collect::<Vec<_>>()
                        );
                    }
                    let parts = item["content"].as_array().ok_or_else(invalid)?;
                    if parts.is_empty() {
                        continue;
                    }
                    if item["role"] != "assistant"
                        || item
                            .get("status")
                            .is_some_and(|status| status != "completed")
                    {
                        return Err(error(Action::Incomplete));
                    }
                    for part in parts {
                        if part["type"] == "refusal" {
                            return Err(error(Action::Incomplete));
                        }
                        if part["type"] != "output_text" {
                            return Err(invalid());
                        }
                        text.push_str(part["text"].as_str().ok_or_else(invalid)?);
                    }
                }
                Some("reasoning") => {
                    if !slot.done || item["encrypted_content"].as_str().is_none_or(str::is_empty) {
                        continue;
                    }
                }
                Some("function_call") => {
                    if !slot.done
                        || item
                            .get("status")
                            .is_some_and(|status| status != "completed")
                    {
                        return Err(error(Action::Incomplete));
                    }
                    if calls.len() >= MAX_CALLS {
                        return Err(error(Action::ResponseTooLarge));
                    }
                    let id = item["call_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or_else(invalid)?;
                    let name = item["name"].as_str().ok_or_else(invalid)?;
                    let arguments = item["arguments"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&slot.arguments);
                    if request.tool_choice == ToolChoice::None
                        || !request.tools.iter().any(|tool| tool.name == name)
                        || !ids.insert(id.to_owned())
                        || !serde_json::from_str::<Value>(arguments)
                            .is_ok_and(|value| value.is_object())
                    {
                        return Err(invalid());
                    }
                    let call = ToolCall {
                        id: id.to_owned(),
                        name: name.to_owned(),
                        arguments_json: arguments.to_owned(),
                    };
                    item["status"] = json!("completed");
                    item["arguments"] = json!(call.arguments_json);
                    calls.push(call);
                }
                _ => return Err(invalid()),
            }
            items.push(item);
        }
        if calls.is_empty()
            && (text.trim().is_empty() || request.tool_choice == ToolChoice::Required)
        {
            return Err(error(Action::Incomplete));
        }
        let finish_reason = if calls.is_empty() {
            FinishReason::Completed
        } else {
            FinishReason::ToolCalls
        };
        let replay = ProviderReplay::new(
            P,
            json!({"connection":request.connection, "model":request.model, "items":items, "session":session}),
        );
        Ok(ModelReply {
            text,
            tool_calls: calls,
            replay: Some(replay),
            usage,
            finish_reason,
        })
    }
}

fn index(event: &Value, key: &str) -> Result<usize, ProviderError> {
    event[key]
        .as_u64()
        .filter(|&index| index < MAX_ITEMS as u64)
        .map(|index| index as usize)
        .ok_or_else(invalid)
}

fn value_bytes(value: &Value) -> usize {
    match value {
        Value::String(value) => value.len(),
        Value::Array(value) => value.iter().map(value_bytes).sum(),
        Value::Object(value) => value
            .iter()
            .map(|(key, val)| key.len() + value_bytes(val))
            .sum(),
        _ => 8,
    }
}
