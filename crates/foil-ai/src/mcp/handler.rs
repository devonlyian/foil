//! The four MCP tools. Arguments are checked here; only valid requests reach the host.

use std::sync::Arc;

use hyper::{header::USER_AGENT, http::request::Parts};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
        ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{
    mpsc::{self, error::TrySendError},
    oneshot,
};
use uuid::Uuid;

use super::{McpCall, McpRefusal, McpRequest};
use crate::{
    CancellationToken,
    provider::ToolCall as NativeCall,
    tools::{
        AddMidiClip, CreateInstrumentClip, EditMidi, MeasureRange, PermissionMode, ReadMidi,
        ReplyKind, Subject, ToolCall, ToolError, ToolId, ToolName, parse_reply, schema,
    },
};

pub(super) type Service = StreamableHttpService<Handler, NeverSessionManager>;

const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_SUMMARY_CHARS: usize = 2000;
const MAX_CLIENT_CHARS: usize = 64;
const PROPOSE: &str = "propose_edits";
const INVALID_PROPOSAL: &str = "invalid arguments for propose_edits: expected base_revision, a \
    summary of 1 to 2000 characters and at least one edit with its tool and arguments";

const INSTRUCTIONS: &str = "Read the song open in Foil and propose MIDI edits to it. Call \
session_summary first: it lists tracks, clips, their IDs and the revision. Pulses are integers \
measured from the start of the song (960 per quarter note; the length of a bar follows the time \
signature in effect, listed in timing.meters; a row with pulses_into_bar starts that far into its \
bar) and ends are exclusive. If timing.truncated is true, later tempo or time signature changes are \
missing. Track, clip and event IDs are decimal strings. \
Channels are 0-15; pitch, controller and CC value are 0-127; velocity is 1-127. propose_edits \
changes nothing by itself: the user reviews the proposal in Foil and applies or dismisses it, \
which session_summary reports under review.";

pub(super) fn service(calls: mpsc::Sender<McpCall>, stop: CancellationToken) -> Service {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation()
        .with_max_request_body_bytes(MAX_BODY_BYTES)
        .with_cancellation_token(stop.child_token());
    let handler = Handler {
        calls,
        stop,
        tools: tools().into(),
    };
    StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

#[derive(Clone)]
pub(super) struct Handler {
    calls: mpsc::Sender<McpCall>,
    stop: CancellationToken,
    tools: Arc<[Tool]>,
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("foil", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.to_vec()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if !self.tools.iter().any(|tool| tool.name == request.name) {
            return Err(ErrorData::invalid_params("unknown tool", None));
        }
        let result = match parse(&request.name, request.arguments.unwrap_or_default()) {
            Ok(request) => match self.forward(request, &context).await {
                Ok(value) => CallToolResult::structured(value),
                Err(refusal) => failure(refusal.to_string()),
            },
            Err(reason) => failure(reason),
        };
        Ok(result.into())
    }
}

impl Handler {
    async fn forward(
        &self,
        request: McpRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, McpRefusal> {
        // A child of `stop`, so dropping the server cancels queued and running calls at once.
        let cancel = self.stop.child_token();
        let (reply, answer) = oneshot::channel();
        let call = McpCall {
            id: Uuid::new_v4(),
            client: client_name(context),
            protocol: context
                .protocol_version()
                .unwrap_or(ProtocolVersion::V_2025_03_26)
                .to_string(),
            request,
            cancel: cancel.clone(),
            reply,
        };
        self.calls.try_send(call).map_err(|error| match error {
            TrySendError::Full(_) => McpRefusal::Busy,
            TrySendError::Closed(_) => McpRefusal::Unavailable,
        })?;
        // Also cancels if this request is torn down without returning.
        let disconnected = cancel.drop_guard();
        tokio::select! {
            answer = answer => {
                disconnected.disarm();
                answer.unwrap_or(Err(McpRefusal::Unavailable))
            }
            () = context.ct.cancelled() => Err(McpRefusal::Stopped),
        }
    }
}

fn failure(reason: String) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(reason)])
}

fn client_name(context: &RequestContext<RoleServer>) -> String {
    let clean = |name: &str| {
        let name: String = name.chars().filter(|c| !c.is_control()).collect();
        let name: String = name.trim().chars().take(MAX_CLIENT_CHARS).collect();
        let name = name.trim_end();
        (!name.is_empty()).then(|| name.to_owned())
    };
    let declared = context
        .meta
        .client_info()
        .and_then(|info| clean(&info.name));
    let agent = || {
        let agent = context.extensions.get::<Parts>()?.headers.get(USER_AGENT)?;
        let product = agent.to_str().ok()?.split_whitespace().next()?;
        clean(product.split('/').next()?)
    };
    declared
        .or_else(agent)
        .unwrap_or_else(|| "MCP client".into())
}

/// The arguments of `measure_range`, which measures one track rather than the approved scope.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TrackRange {
    track_id: ToolId,
    start_pulse: u64,
    end_pulse: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    base_revision: u64,
    summary: String,
    edits: Vec<Edit>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    tool: String,
    arguments: Value,
}

/// `name` is one of the listed tools. The error text is returned to the client.
fn parse(name: &str, arguments: JsonObject) -> Result<McpRequest, String> {
    let arguments = Value::Object(arguments);
    if name == PROPOSE {
        return propose(arguments);
    }
    if name == ToolName::MeasureRange.as_str() {
        let invalid = || ToolError::InvalidArguments(ToolName::MeasureRange).to_string();
        let range = TrackRange::deserialize(arguments).map_err(|_| invalid())?;
        if range.start_pulse >= range.end_pulse {
            return Err(ToolError::InvalidRange.to_string());
        }
        return Ok(McpRequest::Measure {
            track: range.track_id,
            range: MeasureRange {
                start_pulse: range.start_pulse,
                end_pulse: range.end_pulse,
            },
        });
    }
    let call = native(0, name.to_owned(), &arguments);
    let reply = parse_reply(String::new(), &[call], Subject::Midi, PermissionMode::Ask)
        .map_err(|error| error.to_string())?;
    match reply.calls.into_iter().next() {
        Some(ToolCall::SessionSummary) => Ok(McpRequest::Summary),
        Some(ToolCall::ReadMidi(read)) => Ok(McpRequest::ReadMidi(read)),
        _ => Err(ToolError::InvalidReply.to_string()),
    }
}

/// The whole batch passes the Assistant's own checks, or none of it reaches the host.
fn propose(arguments: Value) -> Result<McpRequest, String> {
    let proposal = Proposal::deserialize(arguments).map_err(|_| INVALID_PROPOSAL)?;
    if proposal.summary.trim().is_empty()
        || proposal.summary.chars().count() > MAX_SUMMARY_CHARS
        || proposal.edits.is_empty()
    {
        return Err(INVALID_PROPOSAL.into());
    }
    let calls: Vec<_> = proposal
        .edits
        .into_iter()
        .enumerate()
        .map(|(index, edit)| native(index, edit.tool, &edit.arguments))
        .collect();
    let reply = parse_reply(
        proposal.summary,
        &calls,
        Subject::Midi,
        PermissionMode::Agent,
    )
    .map_err(|error| error.to_string())?;
    if reply.kind != ReplyKind::Proposal {
        return Err(ToolError::InvalidReply.to_string());
    }
    Ok(McpRequest::Propose {
        base_revision: proposal.base_revision,
        reply,
    })
}

fn native(index: usize, name: String, arguments: &Value) -> NativeCall {
    NativeCall {
        id: index.to_string(),
        name,
        arguments_json: arguments.to_string(),
    }
}

/// Always all four: clients cache the list, so permissions are enforced when a tool is called.
fn tools() -> Vec<Tool> {
    let read = |name: ToolName, description: &'static str, parameters: Value| {
        Tool::new(name.as_str(), description, object(parameters))
            .with_annotations(ToolAnnotations::new().read_only(true))
    };
    let edit = |name: ToolName, arguments: Value| {
        json!({
            "type": "object",
            "properties": {
                "tool": { "type": "string", "const": name.as_str() },
                "arguments": arguments,
            },
            "required": ["tool", "arguments"],
            "additionalProperties": false,
        })
    };
    let propose = json!({
        "type": "object",
        "properties": {
            "base_revision": { "type": "integer" },
            "summary": { "type": "string", "minLength": 1, "maxLength": MAX_SUMMARY_CHARS },
            "edits": {
                "type": "array",
                "minItems": 1,
                "items": { "oneOf": [
                    edit(ToolName::CreateInstrumentClip, schema::<CreateInstrumentClip>()),
                    edit(ToolName::AddMidiClip, schema::<AddMidiClip>()),
                    edit(ToolName::EditMidi, schema::<EditMidi>()),
                ] },
            },
        },
        "required": ["base_revision", "summary", "edits"],
        "additionalProperties": false,
    });
    vec![
        read(
            ToolName::SessionSummary,
            "List the open song's tracks, clips, tempo, selection, revision and review state.",
            json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false,
            }),
        ),
        read(
            ToolName::ReadMidi,
            "Read the notes and CC events in part of a MIDI clip.",
            schema::<ReadMidi>(),
        ),
        read(
            ToolName::MeasureRange,
            "Measure the audio of one track over a range. No audio is returned.",
            schema::<TrackRange>(),
        ),
        Tool::new(
            PROPOSE,
            "Propose edits for the user to review in Foil. base_revision is the revision from \
             session_summary. create_instrument_clip adds a new Foil Piano track with a clip, \
             add_midi_clip fills an empty range of an instrument track, and edit_midi patches \
             one clip. Give every field, with [] for unused lists and all new values for an update.",
            object(propose),
        ),
    ]
}

fn object(schema: Value) -> JsonObject {
    match schema {
        Value::Object(object) => object,
        _ => JsonObject::new(),
    }
}
