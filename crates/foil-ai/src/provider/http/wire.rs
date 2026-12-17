use std::collections::HashMap;

use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{
    Action, FinishReason, ModelMessage, ModelReply, ModelRequest, ProviderError, ProviderId,
    ProviderReplay, Support, ToolCall, ToolChoice, ToolSpec, Usage,
};
use super::{nonempty, number};

pub(super) enum Endpoint {
    Fixed(&'static str),
    Gemini(String),
}

pub(super) fn encode(
    p: ProviderId,
    request: &ModelRequest,
    structured_support: Support,
) -> Result<(Endpoint, Value), ProviderError> {
    let ModelRequest {
        model,
        instructions,
        messages,
        tools,
        tool_choice,
        output_schema,
        max_output_tokens: limit,
        ..
    } = request;
    let invalid = || ProviderError::new(p, Action::InvalidRequest);
    let tools = if *tool_choice == ToolChoice::None {
        &[]
    } else {
        tools.as_slice()
    };
    let (path, body) = match p {
        ProviderId::OpenAi => {
            let mut body = json!({"model":model,"input":responses_messages(p, messages),"store":false,"stream":false});
            if let Some(limit) = limit {
                body["max_output_tokens"] = json!(limit);
            }
            if !instructions.is_empty() {
                body["instructions"] = json!(instructions);
            }
            if !tools.is_empty() {
                body["tools"] = Value::Array(
                    tools
                        .iter()
                        .map(|tool| {
                            let mut spec = function(tool, true);
                            spec["type"] = json!("function");
                            spec
                        })
                        .collect(),
                );
                body["tool_choice"] = json!(tool_choice.as_str());
                body["include"] = json!(["reasoning.encrypted_content"]);
            }
            if let Some(schema) = output_schema {
                body["text"] = json!({"format":{"type":"json_schema","name":"foil_reply","strict":true,"schema":schema}});
            }
            ("responses", body)
        }
        ProviderId::OpenRouter
        | ProviderId::OpenAiCompatible
        | ProviderId::LmStudio
        | ProviderId::LlamaCpp => {
            let mut body = json!({"model":model,"messages":chat_messages(p, instructions, messages)?,"stream":false});
            if let Some(limit) = limit {
                let field = if matches!(p, ProviderId::LmStudio | ProviderId::LlamaCpp) {
                    "max_tokens"
                } else {
                    "max_completion_tokens"
                };
                body[field] = json!(limit);
            }
            if p == ProviderId::OpenRouter {
                body["provider"] = json!({"allow_fallbacks":false,"require_parameters":!tools.is_empty() || output_schema.is_some()});
            }
            if !tools.is_empty() {
                body["tools"] = Value::Array(tools.iter().map(|tool| json!({"type":"function","function":function(tool, p == ProviderId::OpenRouter)})).collect());
                body["tool_choice"] = json!(tool_choice.as_str());
            }
            if let Some(schema) = output_schema {
                body["response_format"] = json!({"type":"json_schema","json_schema":{"name":"foil_reply","strict":true,"schema":schema}});
            }
            ("chat/completions", body)
        }
        ProviderId::Anthropic => {
            let mut body = json!({"model":model,"max_tokens":limit.ok_or_else(invalid)?,"messages":anthropic_messages(p, messages)?,"stream":false});
            if !instructions.is_empty() {
                body["system"] = json!(instructions);
            }
            if !tools.is_empty() {
                body["tools"] = Value::Array(tools.iter().map(|tool| {
                    let mut spec = json!({"name":tool.name,"description":tool.description,"input_schema":tool.parameters});
                    if structured_support == Support::Supported { spec["strict"] = json!(true); }
                    spec
                }).collect());
                body["tool_choice"] = json!({"type":if *tool_choice == ToolChoice::Required { "any" } else { "auto" }});
            }
            if let Some(schema) = output_schema {
                body["output_config"] = json!({"format":{"type":"json_schema","schema":schema}});
            }
            ("messages", body)
        }
        ProviderId::Gemini => {
            let model = model.strip_prefix("models/").unwrap_or(model);
            if model.is_empty()
                || !model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return Err(invalid());
            }
            let v3_or_later = gemini_v3_or_later(model);
            let mut body = json!({"contents":gemini_messages(p, messages, v3_or_later)?});
            if let Some(limit) = limit {
                body["generationConfig"]["maxOutputTokens"] = json!(limit);
            }
            if !instructions.is_empty() {
                body["systemInstruction"] = json!({"parts":[{"text":instructions}]});
            }
            if !tools.is_empty() {
                let declarations: Vec<_> = tools.iter().map(|tool| json!({
                    "name":tool.name,"description":tool.description,"parametersJsonSchema":tool.parameters
                })).collect();
                body["tools"] = json!([{"functionDeclarations":declarations}]);
                let mode = if *tool_choice == ToolChoice::Required {
                    "ANY"
                } else if v3_or_later {
                    "VALIDATED"
                } else {
                    "AUTO"
                };
                body["toolConfig"] = json!({"functionCallingConfig":{"mode":mode}});
            }
            if let Some(schema) = output_schema {
                body["generationConfig"]["responseMimeType"] = json!("application/json");
                body["generationConfig"]["responseJsonSchema"] = schema.clone();
            }
            return Ok((Endpoint::Gemini(model.into()), body));
        }
        ProviderId::Ollama => {
            let mut body = json!({"model":model,"messages":chat_messages(p, instructions, messages)?,"stream":false});
            if let Some(limit) = limit {
                body["options"]["num_predict"] = json!(limit);
            }
            if !tools.is_empty() {
                body["tools"] = Value::Array(
                    tools
                        .iter()
                        .map(|tool| json!({"type":"function","function":function(tool, false)}))
                        .collect(),
                );
            }
            if let Some(schema) = output_schema {
                body["format"] = schema.clone();
            }
            ("chat", body)
        }
        ProviderId::Codex => return Err(invalid()),
    };
    Ok((Endpoint::Fixed(path), body))
}

fn function(tool: &ToolSpec, strict: bool) -> Value {
    let mut value =
        json!({"name":tool.name,"description":tool.description,"parameters":tool.parameters});
    if strict {
        value["strict"] = json!(true);
    }
    value
}

// Pi's google-shared.ts uses validated tool sampling and call IDs for Gemini 3+.
fn gemini_v3_or_later(model: &str) -> bool {
    model
        .strip_prefix("gemini-")
        .and_then(|rest| rest.split(['.', '-']).next())
        .and_then(|version| version.parse::<u16>().ok())
        .is_some_and(|version| version >= 3)
}

fn replay(p: ProviderId, replay: &Option<ProviderReplay>) -> Option<&Value> {
    replay.as_ref()?.for_provider(p)
}

fn responses_messages(p: ProviderId, messages: &[ModelMessage]) -> Vec<Value> {
    let mut input = Vec::new();
    for message in messages {
        match message {
            ModelMessage::User { text } => input.push(json!({"role":"user","content":text})),
            ModelMessage::Assistant {
                text,
                tool_calls,
                replay: saved,
            } => {
                if let Some(items) = replay(p, saved).and_then(Value::as_array) {
                    input.extend(items.iter().cloned());
                    continue;
                }
                if !text.is_empty() {
                    input.push(json!({"role":"assistant","content":text}));
                }
                input.extend(tool_calls.iter().map(|call| json!({"type":"function_call","call_id":call.id,"name":call.name,"arguments":call.arguments_json})));
            }
            ModelMessage::ToolResult {
                call_id,
                output_json,
            } => input.push(
                json!({"type":"function_call_output","call_id":call_id,"output":output_json}),
            ),
        }
    }
    input
}

fn chat_messages(
    p: ProviderId,
    instructions: &str,
    messages: &[ModelMessage],
) -> Result<Vec<Value>, ProviderError> {
    let ollama = p == ProviderId::Ollama;
    let invalid = || ProviderError::new(p, Action::InvalidRequest);
    let mut names = HashMap::new();
    let mut input = Vec::new();
    if !instructions.is_empty() {
        input.push(json!({"role":"system","content":instructions}));
    }
    for message in messages {
        match message {
            ModelMessage::User { text } => input.push(json!({"role":"user","content":text})),
            ModelMessage::Assistant {
                text,
                tool_calls,
                replay: saved,
            } => {
                let mut message = json!({"role":"assistant","content":text});
                if !tool_calls.is_empty() {
                    message["tool_calls"] = Value::Array(tool_calls.iter().enumerate().map(|(index, call)| {
                        if ollama {
                            names.insert(call.id.as_str(), call.name.as_str());
                            Ok(json!({"type":"function","function":{"index":index,"name":call.name,"arguments":object(p, &call.arguments_json)?}}))
                        } else {
                            Ok(json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments_json}}))
                        }
                    }).collect::<Result<_, ProviderError>>()?);
                }
                if let Some(saved) = replay(p, saved).and_then(Value::as_object) {
                    for (field, value) in saved {
                        message[field] = value.clone();
                    }
                }
                input.push(message);
            }
            ModelMessage::ToolResult {
                call_id,
                output_json,
            } => {
                let (field, id) = if ollama {
                    (
                        "tool_name",
                        *names.get(call_id.as_str()).ok_or_else(invalid)?,
                    )
                } else {
                    ("tool_call_id", call_id.as_str())
                };
                input.push(json!({"role":"tool",(field):id,"content":output_json}));
            }
        }
    }
    Ok(input)
}

fn anthropic_messages(
    p: ProviderId,
    messages: &[ModelMessage],
) -> Result<Vec<Value>, ProviderError> {
    grouped_messages(
        messages,
        |message, _| match message {
            ModelMessage::User { text } => Ok(("user", vec![json!({"type":"text","text":text})])),
            ModelMessage::Assistant {
                text,
                tool_calls,
                replay: saved,
            } => {
                let blocks = if let Some(blocks) = replay(p, saved).and_then(Value::as_array) {
                    blocks.clone()
                } else {
                    let mut blocks = Vec::new();
                    if !text.is_empty() {
                        blocks.push(json!({"type":"text","text":text}));
                    }
                    for call in tool_calls {
                        blocks.push(json!({"type":"tool_use","id":call.id,"name":call.name,"input":object(p, &call.arguments_json)?}));
                    }
                    blocks
                };
                Ok(("assistant", blocks))
            }
            ModelMessage::ToolResult {
                call_id,
                output_json,
            } => Ok((
                "user",
                vec![json!({"type":"tool_result","tool_use_id":call_id,"content":output_json})],
            )),
        },
        "content",
    )
}

fn gemini_messages(
    p: ProviderId,
    messages: &[ModelMessage],
    require_ids: bool,
) -> Result<Vec<Value>, ProviderError> {
    grouped_messages(
        messages,
        |message, names| match message {
            ModelMessage::User { text } => Ok(("user", vec![json!({"text":text})])),
            ModelMessage::Assistant {
                text,
                tool_calls,
                replay: saved,
            } => {
                // Gemini's thought signatures must round-trip in the original order and part.
                let mut parts = if let Some(parts) = replay(p, saved).and_then(Value::as_array) {
                    parts.clone()
                } else {
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({"text":text}));
                    }
                    for call in tool_calls {
                        parts.push(json!({"functionCall":{"name":call.name,"args":object(p, &call.arguments_json)?}}));
                    }
                    parts
                };
                let functions = parts
                    .iter_mut()
                    .filter_map(|part| part.get_mut("functionCall"));
                for (call, function) in tool_calls.iter().zip(functions) {
                    if require_ids && nonempty(&function["id"]).is_none() {
                        function["id"] = json!(call.id);
                    }
                    names.insert(
                        call.id.as_str(),
                        (
                            call.name.as_str(),
                            nonempty(&function["id"]).map(str::to_owned),
                        ),
                    );
                }
                Ok(("model", parts))
            }
            ModelMessage::ToolResult {
                call_id,
                output_json,
            } => {
                let (name, wire_id) = names
                    .get(call_id.as_str())
                    .ok_or_else(|| ProviderError::new(p, Action::InvalidRequest))?;
                let mut response = json!({"name":name,"response":object(p, output_json)?});
                if let Some(id) = wire_id {
                    response["id"] = json!(id);
                }
                Ok(("user", vec![json!({"functionResponse":response})]))
            }
        },
        "parts",
    )
}

type CallNames<'a> = HashMap<&'a str, (&'a str, Option<String>)>;
type MessageParts = (&'static str, Vec<Value>);

fn grouped_messages<'a>(
    messages: &'a [ModelMessage],
    mut encode: impl FnMut(&'a ModelMessage, &mut CallNames<'a>) -> Result<MessageParts, ProviderError>,
    field: &str,
) -> Result<Vec<Value>, ProviderError> {
    let mut input = Vec::new();
    let mut names = HashMap::new();
    let mut previous_role = "";
    let mut blocks = Vec::new();
    for message in messages {
        let (role, parts) = encode(message, &mut names)?;
        if !blocks.is_empty() && previous_role != role {
            input.push(json!({"role":previous_role,(field):std::mem::take(&mut blocks)}));
        }
        blocks.extend(parts);
        previous_role = role;
    }
    if !blocks.is_empty() {
        input.push(json!({"role":previous_role,(field):blocks}));
    }
    Ok(input)
}

fn object(p: ProviderId, text: &str) -> Result<Value, ProviderError> {
    serde_json::from_str::<super::UniqueJson>(text)
        .ok()
        .map(|value| value.0)
        .filter(Value::is_object)
        .ok_or_else(|| ProviderError::new(p, Action::InvalidRequest))
}

pub(super) fn decode(
    p: ProviderId,
    data: &Value,
    request: &ModelRequest,
) -> Result<ModelReply, ProviderError> {
    let mut decoded = Decode {
        p,
        text: String::new(),
        calls: Vec::new(),
    };
    let (usage, replay) = match p {
        ProviderId::OpenAi => decoded.responses(data)?,
        ProviderId::OpenRouter
        | ProviderId::OpenAiCompatible
        | ProviderId::LmStudio
        | ProviderId::LlamaCpp
        | ProviderId::Ollama => decoded.chat(data)?,
        ProviderId::Anthropic => decoded.anthropic(data)?,
        ProviderId::Gemini => decoded.gemini(data)?,
        ProviderId::Codex => return Err(decoded.invalid()),
    };
    let Decode {
        text,
        calls: tool_calls,
        ..
    } = decoded;
    if tool_calls.is_empty() {
        if text.trim().is_empty()
            || request.output_schema.is_some()
                && !serde_json::from_str::<super::UniqueJson>(&text)
                    .is_ok_and(|value| value.0.is_object())
        {
            return Err(ProviderError::new(p, Action::InvalidResponse));
        }
        if request.tool_choice == ToolChoice::Required {
            return Err(ProviderError::new(p, Action::Incomplete));
        }
    } else if !request.has_tools() || request.output_schema.is_some() {
        return Err(ProviderError::new(p, Action::InvalidResponse));
    }
    Ok(ModelReply {
        text,
        finish_reason: if tool_calls.is_empty() {
            FinishReason::Completed
        } else {
            FinishReason::ToolCalls
        },
        tool_calls,
        replay: replay.map(|payload| ProviderReplay::new(p, payload)),
        usage,
    })
}

struct Decode {
    p: ProviderId,
    text: String,
    calls: Vec<ToolCall>,
}

impl Decode {
    fn invalid(&self) -> ProviderError {
        ProviderError::new(self.p, Action::InvalidResponse)
    }
    fn incomplete(&self) -> ProviderError {
        ProviderError::new(self.p, Action::Incomplete)
    }

    fn finish(&self, value: &Value, accepted: &[&str]) -> Result<(), ProviderError> {
        match value.as_str() {
            Some(value) if accepted.contains(&value) => Ok(()),
            Some(_) => Err(self.incomplete()),
            None => Err(self.invalid()),
        }
    }

    fn push_text(&mut self, value: &Value) -> Result<(), ProviderError> {
        let text = value.as_str().ok_or_else(|| self.invalid())?;
        self.text.push_str(text);
        Ok(())
    }

    fn string_call(
        &mut self,
        id: &Value,
        name: &Value,
        arguments: &Value,
    ) -> Result<(), ProviderError> {
        let id = nonempty(id).ok_or_else(|| self.invalid())?.into();
        let arguments_json = arguments.as_str().ok_or_else(|| self.invalid())?.into();
        self.call(id, name, arguments_json)
    }

    fn object_call(&mut self, id: String, name: &Value, args: &Value) -> Result<(), ProviderError> {
        if !args.is_object() {
            return Err(self.invalid());
        }
        self.call(id, name, args.to_string())
    }

    fn call(
        &mut self,
        id: String,
        name: &Value,
        arguments_json: String,
    ) -> Result<(), ProviderError> {
        let name = nonempty(name).ok_or_else(|| self.invalid())?.into();
        self.calls.push(ToolCall {
            id,
            name,
            arguments_json,
        });
        Ok(())
    }

    fn responses(&mut self, data: &Value) -> Result<(Usage, Option<Value>), ProviderError> {
        self.finish(&data["status"], &["completed"])?;
        for item in data["output"].as_array().ok_or_else(|| self.invalid())? {
            match item["type"].as_str() {
                Some("reasoning") => {}
                Some("function_call") => {
                    if !item["status"].is_null() {
                        self.finish(&item["status"], &["completed"])?;
                    }
                    self.string_call(&item["call_id"], &item["name"], &item["arguments"])?;
                }
                Some("message") if item["role"] == "assistant" || item["role"].is_null() => {
                    if !item["status"].is_null() {
                        self.finish(&item["status"], &["completed"])?;
                    }
                    for part in item["content"].as_array().ok_or_else(|| self.invalid())? {
                        match part["type"].as_str() {
                            Some("output_text") => self.push_text(&part["text"])?,
                            Some("refusal") => return Err(self.incomplete()),
                            _ => return Err(self.invalid()),
                        }
                    }
                }
                _ => return Err(self.invalid()),
            }
        }
        Ok((
            usage(&data["usage"], "input_tokens", "output_tokens"),
            (!self.calls.is_empty()).then(|| {
                Value::Array(
                    data["output"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|item| {
                            item["type"] == "function_call"
                                || item["type"] == "reasoning"
                                    && !item["encrypted_content"].is_null()
                        })
                        .cloned()
                        .collect(),
                )
            }),
        ))
    }

    fn chat(&mut self, data: &Value) -> Result<(Usage, Option<Value>), ProviderError> {
        let ollama = self.p == ProviderId::Ollama;
        let (message, finish, mut usage) = if ollama {
            if data["done"].as_bool() != Some(true) {
                return Err(self.incomplete());
            }
            if !data["remote_host"].is_null() || !data["remote_model"].is_null() {
                return Err(self.invalid());
            }
            (
                &data["message"],
                &data["done_reason"],
                usage(data, "prompt_eval_count", "eval_count"),
            )
        } else {
            let choice = &data["choices"][0];
            (
                &choice["message"],
                &choice["finish_reason"],
                usage(&data["usage"], "prompt_tokens", "completion_tokens"),
            )
        };
        if self.p == ProviderId::OpenRouter {
            usage.cost_usd = number(&data["usage"]["cost"]);
        }
        if !message["refusal"].is_null() || !message["function_call"].is_null() {
            return Err(self.incomplete());
        }
        if !message["tool_calls"].is_null() {
            for call in message["tool_calls"]
                .as_array()
                .ok_or_else(|| self.invalid())?
            {
                let function = &call["function"];
                if ollama {
                    if !call["type"].is_null() && call["type"] != "function" {
                        return Err(self.invalid());
                    }
                    self.object_call(
                        Uuid::new_v4().to_string(),
                        &function["name"],
                        &function["arguments"],
                    )?;
                } else {
                    if call["type"] != "function" {
                        return Err(self.invalid());
                    }
                    self.string_call(&call["id"], &function["name"], &function["arguments"])?;
                }
            }
        }
        self.finish(
            finish,
            if ollama || self.calls.is_empty() {
                &["stop"]
            } else {
                &["tool_calls"]
            },
        )?;
        if self.calls.is_empty() || !message["content"].is_null() {
            self.push_text(&message["content"])?;
        }
        let fields = if ollama {
            &["thinking"][..]
        } else {
            &["reasoning_details", "reasoning", "reasoning_content"][..]
        };
        let replay = (!self.calls.is_empty())
            .then(|| {
                fields.iter().find_map(|&field| {
                    message
                        .get(field)
                        .filter(|value| !value.is_null())
                        .map(|value| json!({(field):value}))
                })
            })
            .flatten();
        Ok((usage, replay))
    }

    fn anthropic(&mut self, data: &Value) -> Result<(Usage, Option<Value>), ProviderError> {
        let blocks = data["content"].as_array().ok_or_else(|| self.invalid())?;
        for part in blocks {
            match part["type"].as_str() {
                Some("text") => self.push_text(&part["text"])?,
                Some("tool_use") => self.object_call(
                    nonempty(&part["id"]).ok_or_else(|| self.invalid())?.into(),
                    &part["name"],
                    &part["input"],
                )?,
                Some("thinking" | "redacted_thinking") => {}
                _ => return Err(self.invalid()),
            }
        }
        self.finish(
            &data["stop_reason"],
            if self.calls.is_empty() {
                &["end_turn", "stop_sequence"]
            } else {
                &["tool_use"]
            },
        )?;
        Ok((
            usage(&data["usage"], "input_tokens", "output_tokens"),
            (!self.calls.is_empty()).then(|| {
                // Anthropic's thinking-tool-workflows requires the signed assistant message back intact.
                let signed = blocks.iter().any(|block| {
                    matches!(
                        block["type"].as_str(),
                        Some("thinking" | "redacted_thinking")
                    )
                });
                Value::Array(
                    blocks
                        .iter()
                        .filter(|part| signed || part["type"] != "text")
                        .cloned()
                        .collect(),
                )
            }),
        ))
    }

    fn gemini(&mut self, data: &Value) -> Result<(Usage, Option<Value>), ProviderError> {
        if !data["promptFeedback"]["blockReason"].is_null() {
            return Err(self.incomplete());
        }
        let candidate = &data["candidates"][0];
        self.finish(&candidate["finishReason"], &["STOP"])?;
        let parts = candidate["content"]["parts"]
            .as_array()
            .ok_or_else(|| self.invalid())?;
        for part in parts {
            if let Some(call) = part.get("functionCall") {
                let id =
                    nonempty(&call["id"]).map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
                if call["args"].is_null() {
                    self.call(id, &call["name"], "{}".into())?;
                } else {
                    self.object_call(id, &call["name"], &call["args"])?;
                }
            } else if part["thought"].as_bool() != Some(true) {
                self.push_text(&part["text"])?;
            }
        }
        let metadata = &data["usageMetadata"];
        let mut usage = usage(metadata, "promptTokenCount", "candidatesTokenCount");
        if let Some(thoughts) = metadata["thoughtsTokenCount"].as_u64() {
            usage.output_tokens = usage
                .output_tokens
                .and_then(|tokens| tokens.checked_add(thoughts));
        }
        Ok((
            usage,
            (!self.calls.is_empty()).then(|| {
                Value::Array(
                    parts
                        .iter()
                        .filter(|part| {
                            part.get("functionCall").is_some()
                                || part.get("thoughtSignature").is_some()
                        })
                        .cloned()
                        .collect(),
                )
            }),
        ))
    }
}

fn usage(data: &Value, input: &str, output: &str) -> Usage {
    Usage {
        input_tokens: data[input].as_u64(),
        output_tokens: data[output].as_u64(),
        cost_usd: None,
    }
}
