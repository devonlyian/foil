use std::{
    fmt,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderValue};

use serde_json::Value;
use tokio::sync::{Notify, watch};

use super::{ProviderError, ProviderId, TimeoutLimit, types::event_identifier};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StreamPhase {
    #[default]
    Waiting,
    WaitingForKeychain,
    Reasoning,
    ToolArguments,
    Text,
}

/// Counts describe only output received so far. Tool arguments and reasoning
/// text remain private to the stream decoder until a reply is validated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamProgress {
    pub phase: StreamPhase,
    pub output_bytes: u64,
    pub output_tokens: Option<u64>,
}

/// Bounded, latest-value updates for one model call; slow views never queue deltas.
pub struct StreamUpdates(watch::Receiver<Snapshot>);

impl StreamUpdates {
    pub async fn changed(&mut self) -> Option<StreamProgress> {
        self.0.changed().await.ok()?;
        Some(self.0.borrow_and_update().progress)
    }
}

#[derive(Default)]
struct Snapshot {
    progress: StreamProgress,
    wire: WireDiagnostic,
    last_event: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum WireStage {
    #[default]
    LoadingCredentials,
    RefreshingCredentials,
    AwaitingHeaders,
    ReceivedHeaders,
    ReadingBody,
}

impl WireStage {
    fn label(self) -> &'static str {
        match self {
            Self::LoadingCredentials => "loading credentials",
            Self::RefreshingCredentials => "refreshing credentials",
            Self::AwaitingHeaders => "awaiting HTTP response headers",
            Self::ReceivedHeaders => "received HTTP response headers",
            Self::ReadingBody => "reading HTTP response body",
        }
    }
}

/// A bounded summary of the most recent Responses attempt, never response content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct WireDiagnostic {
    pub(super) status: Option<u16>,
    stage: WireStage,
    content_type: Option<&'static str>,
    content_encoding: Option<&'static str>,
    bytes: u64,
    frames: u64,
    first_unknown: Option<Box<str>>,
}

impl fmt::Display for WireDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.stage.label())?;
        if self.status.is_none() {
            f.write_str(" · no HTTP response headers")?;
        }
        write!(
            f,
            " · content-type={} · content-encoding={} · {} bytes received · {} SSE frames",
            self.content_type.unwrap_or("absent"),
            self.content_encoding.unwrap_or("absent"),
            self.bytes,
            self.frames,
        )?;
        if let Some(kind) = &self.first_unknown {
            write!(f, " · first unrecognized event type: {kind}")?;
        }
        Ok(())
    }
}

/// Match the media type without inspecting parameters. A present but invalid
/// value is not missing; only recognized protocol tokens reach diagnostics.
pub(super) fn response_media_type(headers: &HeaderMap) -> Option<&'static str> {
    const TYPES: &[&str] = &[
        "text/event-stream",
        "application/json",
        "application/problem+json",
        "application/x-ndjson",
        "application/jsonl",
        "text/plain",
        "text/html",
        "application/octet-stream",
    ];
    let mut values = headers.get_all(CONTENT_TYPE).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return Some("unrecognized");
    }
    // HTTP accepts opaque bytes in quoted parameters; don't parse the entire
    // field as an ASCII string just to read its type/subtype.
    let token = value
        .as_bytes()
        .split(|&byte| byte == b';')
        .next()
        .unwrap_or_default()
        .trim_ascii();
    Some(
        TYPES
            .iter()
            .copied()
            .find(|kind| token.eq_ignore_ascii_case(kind.as_bytes()))
            .unwrap_or("unrecognized"),
    )
}

fn header_label(header: Option<&HeaderValue>, tokens: &[&'static str]) -> Option<&'static str> {
    header.map(|header| {
        header
            .to_str()
            .ok()
            .and_then(|raw| {
                // Retain only the media type or coding token; parameters can contain arbitrary text.
                let base = raw.split(';').next()?.trim();
                tokens
                    .iter()
                    .copied()
                    .find(|token| token.eq_ignore_ascii_case(base))
            })
            .unwrap_or("unrecognized")
    })
}

fn unknown_event_name(raw: Option<&str>) -> Box<str> {
    // Unknown names are untrusted. Only retain bounded protocol identifiers, not
    // arbitrary strings, URLs, JWTs or credential-shaped values.
    let Some(raw) = raw else {
        return "missing type".into();
    };
    if raw.len() <= 64
        && raw.split_once('.').is_some_and(|(namespace, _)| {
            matches!(namespace, "response" | "responsesapi" | "codex")
        })
        && raw.split('.').all(|part| {
            part.len() <= 32
                && part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && part.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'_'))
        })
    {
        raw.into()
    } else {
        "redacted".into()
    }
}

#[derive(Clone)]
pub(crate) struct StreamMonitor {
    snapshot: watch::Sender<Snapshot>,
    budget: Option<RequestBudget>,
}

impl StreamMonitor {
    pub(crate) fn new() -> Self {
        Self {
            snapshot: watch::Sender::new(Snapshot::default()),
            budget: None,
        }
    }

    pub(crate) fn with_budget(mut self, budget: RequestBudget) -> Self {
        self.budget = Some(budget);
        self
    }

    pub(super) fn budget(&self) -> Option<&RequestBudget> {
        self.budget.as_ref()
    }

    pub(crate) fn updates(&self) -> StreamUpdates {
        StreamUpdates(self.snapshot.subscribe())
    }

    pub(crate) fn progress(&self) -> StreamProgress {
        self.snapshot.borrow().progress
    }

    pub(super) fn stage(&self, stage: WireStage) {
        if stage == WireStage::AwaitingHeaders
            && let Some(budget) = &self.budget
        {
            budget.start(Instant::now());
        }
        self.snapshot.send_if_modified(|snapshot| {
            if stage == WireStage::AwaitingHeaders {
                snapshot.wire = WireDiagnostic {
                    stage,
                    ..WireDiagnostic::default()
                };
            } else {
                snapshot.wire.stage = stage;
            }
            let phase = if stage == WireStage::LoadingCredentials {
                StreamPhase::WaitingForKeychain
            } else {
                StreamPhase::Waiting
            };
            let changed = snapshot.progress.phase != phase;
            snapshot.progress.phase = phase;
            changed
        });
    }

    pub(super) fn headers(&self, status: u16, headers: &HeaderMap) {
        self.snapshot.send_if_modified(|snapshot| {
            let wire = &mut snapshot.wire;
            wire.stage = WireStage::ReceivedHeaders;
            wire.status = Some(status);
            wire.content_type = response_media_type(headers);
            let mut encodings = headers.get_all(CONTENT_ENCODING).iter();
            wire.content_encoding = match (encodings.next(), encodings.next()) {
                (Some(first), None) if first.as_bytes().contains(&b',') => Some("multiple"),
                (Some(_), Some(_)) => Some("multiple"),
                (first, _) => header_label(
                    first,
                    &[
                        "identity", "gzip", "x-gzip", "br", "zstd", "deflate", "compress",
                    ],
                ),
            };
            false
        });
    }

    pub(super) fn received(&self, bytes: usize) {
        self.snapshot.send_if_modified(|snapshot| {
            snapshot.wire.stage = WireStage::ReadingBody;
            snapshot.wire.bytes = snapshot.wire.bytes.saturating_add(bytes as u64);
            false
        });
    }

    pub(super) fn frame(&self, event: Option<&Value>) -> bool {
        let event_type = event.and_then(|event| event["type"].as_str());
        let known = event_type.and_then(event_identifier);
        let phase = match event_type.unwrap_or_default() {
            "response.reasoning_text.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_summary_part.added" => Some(StreamPhase::Reasoning),
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                Some(StreamPhase::ToolArguments)
            }
            "response.output_text.delta" | "response.output_text.done" => Some(StreamPhase::Text),
            "response.output_item.added" | "response.output_item.done" => {
                match event.and_then(|event| event["item"]["type"].as_str()) {
                    Some("reasoning") => Some(StreamPhase::Reasoning),
                    Some("function_call") => Some(StreamPhase::ToolArguments),
                    Some("message") => Some(StreamPhase::Text),
                    _ => None,
                }
            }
            _ => None,
        };
        let bytes = if phase.is_some() {
            event
                .and_then(|event| event["delta"].as_str())
                .map_or(0, str::len) as u64
        } else {
            0
        };
        let tokens = event.and_then(|event| event["response"]["usage"]["output_tokens"].as_u64());
        self.snapshot.send_if_modified(|snapshot| {
            snapshot.wire.frames = snapshot.wire.frames.saturating_add(1);
            if event.is_some() {
                snapshot.last_event = Some(known.unwrap_or("unrecognized"));
                if known.is_none() && snapshot.wire.first_unknown.is_none() {
                    snapshot.wire.first_unknown = Some(unknown_event_name(event_type));
                }
            }
            let progress = &mut snapshot.progress;
            let previous = *progress;
            if let Some(phase) = phase {
                progress.phase = phase;
            }
            progress.output_bytes = progress.output_bytes.saturating_add(bytes);
            if let Some(tokens) = tokens {
                progress.output_tokens = Some(progress.output_tokens.unwrap_or(0).max(tokens));
            }
            // Wake the view for stage changes and visible size increments, not every token.
            progress.phase != previous.phase
                || progress.output_bytes / 256 != previous.output_bytes / 256
                || progress.output_tokens != previous.output_tokens
        });
        known.is_some()
    }

    pub(crate) fn timeout(
        &self,
        provider: ProviderId,
        limit: TimeoutLimit,
        elapsed: Duration,
    ) -> ProviderError {
        ProviderError::timeout(provider, limit, elapsed, self.snapshot.borrow().last_event)
    }

    pub(super) fn diagnose(&self, error: ProviderError) -> ProviderError {
        error.with_wire(self.snapshot.borrow().wire.clone())
    }
}

/// One wall budget shared across the first dispatch, verified reads and later calls.
#[derive(Clone)]
pub(crate) struct RequestBudget(Arc<Budget>);

struct Budget {
    limit: Duration,
    deadline: OnceLock<RequestDeadline>,
    started: Notify,
}

impl RequestBudget {
    pub(crate) fn new(limit: Duration) -> Self {
        Self(Arc::new(Budget {
            limit,
            deadline: OnceLock::new(),
            started: Notify::new(),
        }))
    }

    pub(crate) fn start(&self, now: Instant) {
        if self
            .0
            .deadline
            .set(RequestDeadline::new(now, self.0.limit))
            .is_ok()
        {
            self.0.started.notify_waiters();
        }
    }

    pub(crate) fn deadline(&self) -> Option<RequestDeadline> {
        self.0.deadline.get().copied()
    }

    pub(super) async fn expired(&self) -> RequestDeadline {
        let deadline = loop {
            let started = self.0.started.notified();
            if let Some(deadline) = self.deadline() {
                break deadline;
            }
            started.await;
        };
        tokio::time::sleep_until(deadline.end.into()).await;
        deadline
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RequestDeadline {
    pub(crate) started: Instant,
    pub(crate) end: Instant,
}

impl RequestDeadline {
    pub(crate) fn new(started: Instant, limit: Duration) -> Self {
        Self {
            started,
            end: started + limit,
        }
    }

    pub(crate) fn timeout(
        self,
        provider: ProviderId,
        now: Instant,
        stream: Option<&StreamMonitor>,
    ) -> ProviderError {
        let elapsed = now.saturating_duration_since(self.started);
        let limit = TimeoutLimit::AssistantWall;
        match stream {
            Some(stream) if provider == ProviderId::Codex => {
                stream.diagnose(stream.timeout(provider, limit, elapsed))
            }
            Some(stream) if stream.progress().phase == StreamPhase::WaitingForKeychain => {
                ProviderError::timeout(provider, limit, elapsed, None)
                    .with_expectation(None, "waiting for Keychain access")
            }
            _ => ProviderError::timeout(provider, limit, elapsed, None),
        }
    }
}
