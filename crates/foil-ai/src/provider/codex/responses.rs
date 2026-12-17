use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};

use reqwest::Response;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep_until, timeout_at};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::provider::{
    FinishReason, ModelMessage, ModelReply, ModelRequest, ProviderReplay, ToolCall, ToolChoice,
    Usage, progress::response_media_type,
};

use super::{
    Action, MAX_RESPONSE_BYTES, P, ProviderError, StreamMonitor, TimeoutLimit, error,
    failure_action, http,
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
        input.push(json!({
            "type": "message", "role": "developer",
            "content": [{"type": "input_text", "text": request.instructions}]
        }));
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
        "prompt_cache_key":session,
        "parallel_tool_calls":true, "reasoning":{"effort":"low"}
    });
    // Pi and OMP default to automatic summaries when explicitly reasoning.
    // OMP's Codex compatibility table excludes GPT models before 5.4.
    if supports_summary(&request.model) {
        body["reasoning"]["summary"] = json!("auto");
    }
    if !request.tools.is_empty() {
        body["tool_choice"] = json!(request.tool_choice.as_str());
        // OMP permits explicit non-strict tools. Foil enforces each complete
        // argument object locally, without requiring the provider to rewrite optional fields.
        body["tools"] = Value::Array(
            request
                .tools
                .iter()
                .map(|tool| {
                    json!({
                        "type":"function", "name":tool.name, "description":tool.description,
                        "strict":false, "parameters":tool.parameters
                    })
                })
                .collect(),
        );
    }
    Body {
        value: body,
        session,
    }
}

fn supports_summary(model: &str) -> bool {
    match model.strip_prefix("gpt-5") {
        Some(tail) if tail.is_empty() || tail.starts_with('-') => false,
        Some(tail) => tail
            .strip_prefix('.')
            .and_then(|release| release.split('-').next())
            .and_then(|minor| minor.parse::<u32>().ok())
            .is_none_or(|minor| minor >= 4),
        None => !model.starts_with("codex-mini"),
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

pub(super) struct StreamClock {
    pub started: Instant,
    pub first_event: Instant,
    pub idle: Duration,
}

pub(super) async fn read(
    mut response: Response,
    request: ModelRequest,
    session: String,
    stream: &StreamMonitor,
    clock: StreamClock,
) -> Result<ModelReply, ProviderError> {
    // Pi and OMP read the successful response as SSE even without Content-Type.
    // An omitted header says nothing about framing; the SSE terminal event
    // still must pass the same validation before Foil returns a reply.
    let media_type = response_media_type(response.headers());
    if let Some(media_type) = media_type
        && media_type != "text/event-stream"
    {
        let body: Option<Value> =
            if matches!(media_type, "application/json" | "application/problem+json") {
                timeout_at(
                    clock.first_event,
                    http::read_json_observed(response, P, |bytes| stream.received(bytes)),
                )
                .await
                .map_err(|_| {
                    stream.timeout(P, TimeoutLimit::FirstStreamEvent, clock.started.elapsed())
                })?
                .ok()
            } else {
                None
            };
        let error = error(
            body.as_ref()
                .and_then(failure_action)
                .unwrap_or(Action::InvalidResponse),
        )
        .with_expectation(None, "expected a text/event-stream response");
        return Err(match body {
            Some(body) => error.with_upstream(&body),
            None => error,
        });
    }
    let mut decoder = Decoder::default();
    let mut output = Output::default();
    let mut limit = TimeoutLimit::FirstStreamEvent;
    let timer = sleep_until(clock.first_event);
    tokio::pin!(timer);
    loop {
        let chunk = tokio::select! {
            biased;
            () = &mut timer => return Err(stream.timeout(P, limit, clock.started.elapsed())),
            chunk = response.chunk() => chunk.map_err(|error| {
                http::transport_error(P, error, clock.started.elapsed())
                    .with_expectation(None, "stream interrupted before a terminal response event")
            })?,
        };
        let Some(chunk) = chunk else { break };
        stream.received(chunk.len());
        for &byte in &chunk {
            if let Some(frame) = decoder.byte(byte)?
                && let Some((event, recognized)) = frame.observe(stream)?
            {
                // Comments, empty frames, and bytes in an unfinished event cannot
                // indefinitely postpone the deadline for a real Responses event.
                if recognized {
                    limit = TimeoutLimit::StreamIdle;
                    timer.as_mut().reset(Instant::now() + clock.idle);
                }
                if let Some((kind, terminal)) = output.event(event)? {
                    return output.finish(kind, terminal, request, session);
                }
            }
        }
    }
    if let Some(frame) = decoder.end()
        && let Some((event, _)) = frame.observe(stream)?
        && let Some((kind, terminal)) = output.event(event)?
    {
        return output.finish(kind, terminal, request, session);
    }
    Err(malformed(None, "terminal response event missing"))
}

fn malformed(event: Option<&str>, expectation: &'static str) -> ProviderError {
    error(Action::InvalidResponse).with_expectation(event, expectation)
}

fn malformed_event(event: &Value, expectation: &'static str) -> ProviderError {
    malformed(event["type"].as_str(), expectation)
}

#[derive(Default)]
struct Decoder {
    line: Zeroizing<Vec<u8>>,
    data: Zeroizing<Vec<u8>>,
    event_name: Zeroizing<Vec<u8>>,
    size: usize,
    cr: bool,
    started: bool,
    has_lines: bool,
}

/// Includes raw framed blocks without JSON, such as comments and control lines.
/// Nothing from those lines is retained for diagnostics.
struct Frame(Result<Option<Value>, ProviderError>);

impl Frame {
    fn observe(self, stream: &StreamMonitor) -> Result<Option<(Value, bool)>, ProviderError> {
        let recognized = stream.frame(self.0.as_ref().ok().and_then(Option::as_ref));
        self.0.map(|event| event.map(|event| (event, recognized)))
    }
}

impl Decoder {
    fn byte(&mut self, byte: u8) -> Result<Option<Frame>, ProviderError> {
        if std::mem::replace(&mut self.cr, byte == b'\r') && byte == b'\n' {
            return Ok(None);
        }
        self.size += 1;
        if self.size > MAX_RESPONSE_BYTES {
            return Err(error(Action::ResponseTooLarge).with_expectation(
                std::str::from_utf8(&self.event_name).ok(),
                "stream event exceeds 4 MiB",
            ));
        }
        if byte != b'\r' && byte != b'\n' {
            self.line.push(byte);
            return Ok(None);
        }
        if self.line.is_empty() {
            self.size = 0;
            return Ok(self.dispatch());
        }
        self.read_line();
        Ok(None)
    }

    fn end(mut self) -> Option<Frame> {
        // Match Pi and OMP: a complete JSON frame can be terminated by EOF,
        // but truncated data still can't supply a terminal Responses event.
        if !self.line.is_empty() {
            self.read_line();
        }
        self.dispatch()
    }

    fn read_line(&mut self) {
        let line = if std::mem::replace(&mut self.started, true) {
            self.line.as_slice()
        } else {
            self.line
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.line)
        };
        self.has_lines |= !line.is_empty();
        let (field, value) = match line.iter().position(|&byte| byte == b':') {
            Some(colon) => (&line[..colon], &line[colon + 1..]),
            None => (line, &[][..]),
        };
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match field {
            b"data" => {
                self.data.extend_from_slice(value);
                self.data.push(b'\n');
            }
            b"event" => {
                self.event_name.clear();
                self.event_name.extend_from_slice(value);
            }
            // Comments and reconnection fields (`id`, `retry`) don't feed the
            // payload. Foil never silently reconnects or replays a model request.
            _ => {}
        }
        self.line.clear();
    }

    fn dispatch(&mut self) -> Option<Frame> {
        if !std::mem::take(&mut self.has_lines) {
            return None;
        }
        let name = std::str::from_utf8(&self.event_name)
            .ok()
            .filter(|name| !name.is_empty());
        let data = self.data.trim_ascii();
        let parsed = match data {
            b"" => Ok(None), // Keep-alives need not be valid JSON.
            b"[DONE]" => Err(malformed(
                name,
                "received [DONE] before a terminal response event",
            )),
            _ => serde_json::from_slice::<Value>(data)
                .map(|mut value| {
                    if let Some(name) = name
                        && let Some(object) = value.as_object_mut()
                        && !object.contains_key("type")
                    {
                        object.insert("type".into(), json!(name));
                    }
                    Some(value)
                })
                .map_err(|_| malformed(name, "stream event data is not JSON")),
        };
        self.data.clear();
        self.event_name.clear();
        Some(Frame(parsed))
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
    fn item(
        &mut self,
        event: &Value,
        index: usize,
        retained: usize,
    ) -> Result<&mut Item, ProviderError> {
        self.retained = self.retained.saturating_add(retained);
        if index >= MAX_ITEMS || self.retained > MAX_RESPONSE_BYTES * 3 {
            return Err(error(Action::ResponseTooLarge)
                .with_expectation(event["type"].as_str(), "too much accumulated output"));
        }
        let item = self.items.entry(index).or_default();
        if item.done {
            return Err(malformed_event(
                event,
                "event addressed an already completed output item",
            ));
        }
        Ok(item)
    }

    fn next_index(&self) -> usize {
        self.items
            .last_key_value()
            .map_or(0, |(index, _)| index + 1)
    }

    fn locate(
        &self,
        event: &Value,
        identity: ItemIdentity<'_>,
        kind: &str,
        allow_unkeyed: bool,
    ) -> Result<Option<usize>, ProviderError> {
        let index = index(event, "output_index")?;
        if let Some(index) = index {
            if self
                .items
                .get(&index)
                .and_then(|slot| slot.item.as_ref())
                .is_some_and(|item| {
                    item["type"] != kind || identity.conflicts(ItemIdentity::of(item))
                })
            {
                return Err(malformed_event(
                    event,
                    "output_index conflicts with the output item's type or identity",
                ));
            }
            return Ok(Some(index));
        }

        // Codex's SSE fixtures (codex-api/src/sse/responses.rs) omit output
        // indexes. Use stable IDs as in OMP's CodexStreamRuntime; don't guess
        // between parallel calls when a fragment has no key.
        let mut exact = None;
        let mut open = None;
        let mut ambiguous = false;
        for (&index, slot) in &self.items {
            let Some(item) = slot.item.as_ref().filter(|item| item["type"] == kind) else {
                continue;
            };
            let prior = ItemIdentity::of(item);
            if identity.matches(prior) {
                if identity.conflicts(prior) || exact.replace(index).is_some() {
                    return Err(malformed_event(
                        event,
                        "output item identity is conflicting or duplicated",
                    ));
                }
            } else if allow_unkeyed && !slot.done && !identity.conflicts(prior) {
                ambiguous |= open.replace(index).is_some();
            }
        }
        Ok(exact.or(if ambiguous { None } else { open }))
    }

    fn event(&mut self, mut event: Value) -> Result<Option<(&'static str, Value)>, ProviderError> {
        match event["type"].as_str() {
            Some("response.output_item.added" | "response.output_item.done") => {
                let done = event["type"] == "response.output_item.done";
                let item = event["item"].take();
                let kind = item["type"]
                    .as_str()
                    .ok_or_else(|| malformed_event(&event, "missing output item type"))?;
                let index = self
                    .locate(&event, ItemIdentity::of(&item), kind, done)?
                    .unwrap_or_else(|| self.next_index());
                let slot = self.item(&event, index, value_bytes(&item))?;
                if let Some(prior) = &slot.item
                    && (!done
                        || prior["type"] != item["type"]
                        || ItemIdentity::of(prior).conflicts(ItemIdentity::of(&item)))
                {
                    return Err(malformed_event(
                        &event,
                        "output item was redeclared or its identity changed",
                    ));
                }
                slot.item = Some(item);
                slot.done = done;
            }
            Some("response.output_text.delta" | "response.output_text.done") => {
                let done = event["type"] == "response.output_text.done";
                let payload = &event[if done { "text" } else { "delta" }];
                if done && payload.is_null() {
                    // Some Codex streams only supply final text on output_item.done.
                    return Ok(None);
                }
                let text = payload
                    .as_str()
                    .ok_or_else(|| malformed_event(&event, "expected output text"))?;
                let part = index(&event, "content_index")?.unwrap_or(0);
                let identity = ItemIdentity::fragment(&event);
                let Some(index) = self.locate(&event, identity, "message", identity.is_empty())?
                else {
                    // A completed message or terminal output can still carry the text.
                    return Ok(None);
                };
                let slot = self.item(&event, index, text.len())?;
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
                let payload = &event[if done { "arguments" } else { "delta" }];
                if done && payload.is_null() {
                    // OMP also ignores this notification when final arguments
                    // arrive only on the completed function-call item.
                    return Ok(None);
                }
                let arguments = payload.as_str().ok_or_else(|| {
                    malformed_event(&event, "expected function arguments as text")
                })?;
                let identity = ItemIdentity::fragment(&event);
                let Some(index) =
                    self.locate(&event, identity, "function_call", identity.is_empty())?
                else {
                    // Do not borrow argument fragments from a sibling call.
                    return Ok(None);
                };
                let item = self.item(&event, index, arguments.len())?;
                if item.arguments_done {
                    return Err(malformed_event(
                        &event,
                        "received arguments after their completion",
                    ));
                }
                if done {
                    item.arguments_done = true;
                    if arguments.is_empty() {
                        return Ok(None);
                    }
                    item.arguments.clear();
                }
                item.arguments.push_str(arguments);
            }
            Some("response.refusal.delta" | "response.refusal.done") => {
                return Err(error(Action::Incomplete)
                    .with_expectation(event["type"].as_str(), "model refused the request"));
            }
            Some("response.completed" | "response.done") => {
                let kind = if event["type"] == "response.completed" {
                    "response.completed"
                } else {
                    "response.done"
                };
                let terminal = event["response"].take();
                if !terminal.is_object() {
                    return Err(malformed(Some(kind), "missing terminal response object"));
                }
                if !terminal["status"].is_null() && terminal["status"] != "completed" {
                    return Err(
                        error(failure_action(&terminal).unwrap_or(Action::Incomplete))
                            .with_expectation(Some(kind), "terminal response did not complete")
                            .with_upstream(&terminal),
                    );
                }
                return Ok(Some((kind, terminal)));
            }
            Some("response.incomplete" | "response.failed" | "response.cancelled" | "error") => {
                let fallback = if event["type"] == "response.failed" || event["type"] == "error" {
                    Action::Retry
                } else {
                    Action::Incomplete
                };
                let failed = error(
                    failure_action(&event["response"])
                        .or_else(|| failure_action(&event))
                        .unwrap_or(fallback),
                )
                .with_expectation(
                    event["type"].as_str(),
                    "provider reported an unsuccessful response",
                );
                return Err(if event["response"].is_object() {
                    failed.with_upstream(&event["response"])
                } else {
                    failed.with_upstream(&event)
                });
            }
            _ => {}
        }
        Ok(None)
    }

    fn finish(
        mut self,
        event: &'static str,
        mut terminal: Value,
        request: ModelRequest,
        session: String,
    ) -> Result<ModelReply, ProviderError> {
        let incomplete =
            |expectation| error(Action::Incomplete).with_expectation(Some(event), expectation);
        let invalid = |expectation| malformed(Some(event), expectation);
        let too_large = |expectation| {
            error(Action::ResponseTooLarge).with_expectation(Some(event), expectation)
        };
        let usage = Usage {
            input_tokens: terminal["usage"]["input_tokens"].as_u64(),
            output_tokens: terminal["usage"]["output_tokens"].as_u64(),
            cost_usd: None,
        };
        // Like Pi's finalizer, treat a null output roster as omitted; the
        // completed items from earlier SSE frames are still authoritative.
        if let Some(items) = terminal
            .get_mut("output")
            .filter(|output| !output.is_null())
            .map(Value::take)
        {
            let Value::Array(items) = items else {
                return Err(invalid("terminal output is not an array"));
            };
            if items.len() > MAX_ITEMS {
                return Err(too_large("terminal response has too many output items"));
            }
            for (index, mut item) in items.into_iter().enumerate() {
                let slot = self.items.entry(index).or_default();
                if let Some(prior) = &slot.item {
                    if prior["type"] != item["type"]
                        || ItemIdentity::of(prior).conflicts(ItemIdentity::of(&item))
                    {
                        return Err(invalid(
                            "terminal output item does not match its streamed identity",
                        ));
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
                None => return Err(invalid("output fragments have no completed item")),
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
                    let parts = item["content"]
                        .as_array()
                        .ok_or_else(|| invalid("assistant message has no content array"))?;
                    if parts.is_empty() {
                        continue;
                    }
                    if item["role"] != "assistant" {
                        return Err(invalid("output message role is not assistant"));
                    }
                    if !item["status"].is_null() && item["status"] != "completed" {
                        return Err(incomplete("assistant message did not complete"));
                    }
                    for part in parts {
                        if part["type"] == "refusal" {
                            return Err(incomplete("model refused the request"));
                        }
                        if part["type"] != "output_text" {
                            return Err(invalid("unsupported assistant message content type"));
                        }
                        text.push_str(
                            part["text"]
                                .as_str()
                                .ok_or_else(|| invalid("output_text part is missing text"))?,
                        );
                    }
                }
                Some("reasoning") => {
                    if !slot.done || item["encrypted_content"].as_str().is_none_or(str::is_empty) {
                        continue;
                    }
                }
                Some("function_call") => {
                    if !slot.done || (!item["status"].is_null() && item["status"] != "completed") {
                        return Err(incomplete("function call did not complete"));
                    }
                    if calls.len() >= MAX_CALLS {
                        return Err(too_large("terminal response has too many function calls"));
                    }
                    let id = item["call_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| invalid("function call is missing call_id"))?;
                    let name = item["name"]
                        .as_str()
                        .ok_or_else(|| invalid("function call is missing its name"))?;
                    let arguments = item["arguments"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&slot.arguments);
                    if request.tool_choice == ToolChoice::None
                        || !request.tools.iter().any(|tool| tool.name == name)
                    {
                        return Err(invalid(
                            "function call was not among this request's allowed tools",
                        ));
                    }
                    if !ids.insert(id.to_owned()) {
                        return Err(invalid("duplicate function call_id"));
                    }
                    if !serde_json::from_str::<Value>(arguments)
                        .is_ok_and(|value| value.is_object())
                    {
                        return Err(invalid("function arguments are not a JSON object"));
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
                // Other provider-side item types are neither executable by Foil nor replayed.
                Some(_) => continue,
                None => return Err(invalid("terminal output item is missing its type")),
            }
            items.push(item);
        }
        if calls.is_empty()
            && (text.trim().is_empty() || request.tool_choice == ToolChoice::Required)
        {
            return Err(incomplete(if request.tool_choice == ToolChoice::Required {
                "the required function call is missing"
            } else {
                "response contains no assistant text or function calls"
            }));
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

#[derive(Clone, Copy)]
struct ItemIdentity<'a> {
    id: Option<&'a str>,
    call_id: Option<&'a str>,
}

impl<'a> ItemIdentity<'a> {
    fn of(item: &'a Value) -> Self {
        Self {
            id: item["id"].as_str(),
            call_id: item["call_id"].as_str(),
        }
    }

    fn fragment(event: &'a Value) -> Self {
        Self {
            id: event["item_id"].as_str(),
            call_id: event["call_id"].as_str(),
        }
    }

    fn is_empty(self) -> bool {
        self.id.is_none() && self.call_id.is_none()
    }

    fn matches(self, other: Self) -> bool {
        self.id.zip(other.id).is_some_and(|(a, b)| a == b)
            || self.call_id.zip(other.call_id).is_some_and(|(a, b)| a == b)
    }

    fn conflicts(self, other: Self) -> bool {
        self.id.zip(other.id).is_some_and(|(a, b)| a != b)
            || self.call_id.zip(other.call_id).is_some_and(|(a, b)| a != b)
    }
}

fn index(event: &Value, key: &str) -> Result<Option<usize>, ProviderError> {
    let value = &event[key];
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_u64()
        .filter(|&index| index < MAX_ITEMS as u64)
        .map(|index| Some(index as usize))
        .ok_or_else(|| {
            malformed_event(
                event,
                if key == "output_index" {
                    "invalid output_index"
                } else {
                    "invalid content_index"
                },
            )
        })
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
