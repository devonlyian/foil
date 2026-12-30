//! Window-local Assistant orchestration. Model output can only reach a read-only
//! host or an isolated proposal validator; approval of music is a separate command.

use std::{
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use foil_project::{
    session::versions::BranchId,
    time::{MeterChange, TempoMap, Transition},
};
use serde::Serialize;
use uuid::Uuid;

mod mix;
pub use mix::*;

use crate::{
    CancellationToken,
    provider::{
        ConnectionGeneration, ConnectionId, ConnectionProfile, FinishReason, ModelMessage,
        ModelReply, ModelRequest, ProviderError, ProviderId, ProviderRegistry, StreamProgress,
        StreamUpdates, Support, ToolChoice, Usage,
        progress::{RequestBudget, StreamMonitor},
    },
    tools::{
        self, AnalyzeMix, CcUpdate, MeasureRange, NoteUpdate, PermissionMode, ReadMidi, ReplyKind,
        Subject, ToolCall, ToolError, ToolId, ToolReply,
    },
};

pub const MAX_MODEL_CALLS: u8 = 4;
pub const WALL_TIME: Duration = Duration::from_secs(180);
pub const MAX_OUTPUT_TOKENS: u32 = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    AwaitingScope,
    Running,
    Verifying,
    Review,
    NeedsReview,
    Applied,
    Discarded,
    Stopped,
    Failed,
}

/// The owner increments the window or permissions generation when its authority
/// is replaced or revoked (including selection of another connection), independently
/// of edits to the working song.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectStamp {
    pub window_generation: u64,
    pub document_id: Uuid,
    pub origin: u64,
    pub branch: BranchId,
    pub revision: u64,
    pub permissions_generation: u64,
}

impl ProjectStamp {
    fn same_authority(self, current: Self) -> bool {
        Self {
            revision: current.revision,
            ..self
        } == current
    }
}

/// The complete allowlist of musical fields initially sent to a model. These IDs
/// are anonymous and scoped to this document; the host resolves them locally.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Targets {
    NewInstrument {
        tempo_bpm: Option<u16>,
    },
    Tracks(Vec<ToolId>),
    /// Every channel, by the IDs that `read_mixer` gives.
    Mix,
}

/// Rows of each kind that one [`TimingSummary`] may hold.
const MAX_TIMING_ROWS: usize = 128;

/// Tempo and time signatures over `from_pulse..through_pulse`, and nothing else of the song:
/// no markers, names, events, or positions and tempos outside the range. Only [`Self::new`]
/// builds one, so a scope cannot disclose rows of its own.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TimingSummary {
    from_pulse: u64,
    through_pulse: u64,
    tempos: Vec<TempoSegment>,
    meters: Vec<MeterSegment>,
    truncated: bool,
}

/// The part of the stretch between two tempo points that lies in the summarized range.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct TempoSegment {
    start_pulse: u64,
    end_pulse: u64,
    bpm: f64,
    /// A curve that the range cuts is a section.
    transition: TransitionKind,
    bend: i8,
    /// The tempo a ramp or section reaches at `end_pulse`.
    #[serde(skip_serializing_if = "Option::is_none")]
    end_bpm: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TransitionKind {
    Hold,
    Ramp,
    Section,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct MeterSegment {
    /// The bar that holds `start_pulse`.
    bar: u64,
    start_pulse: u64,
    /// Nonzero only when the range starts inside a bar.
    #[serde(skip_serializing_if = "is_zero")]
    pulses_into_bar: u64,
    numerator: u8,
    denominator: u8,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl TimingSummary {
    /// Whether later rows were left out; a narrower range shows them.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn new(map: &TempoMap, from_pulse: u64, through_pulse: u64) -> Self {
        let points = map.points();
        // The first point is at pulse 0, so one always covers `from_pulse`.
        let first = points.partition_point(|point| point.pulse() <= from_pulse) - 1;
        let last = points
            .partition_point(|point| point.pulse() < through_pulse)
            .max(first + 1);
        let end = last.min(first + MAX_TIMING_ROWS);
        let tempos = (first..end)
            .map(|index| {
                let point = points[index];
                let next = points.get(index + 1);
                let start_pulse = point.pulse().max(from_pulse);
                let end_pulse = next.map_or(through_pulse, |next| next.pulse().min(through_pulse));
                let cut_end = next.is_some_and(|next| through_pulse < next.pulse());
                let (transition, bend, end_bpm) = match point.transition() {
                    Transition::Hold => (TransitionKind::Hold, 0, None),
                    Transition::Ramp { bend, end } => (
                        // Part of a curve does not have the shape of a whole ramp.
                        if bend != 0 && (cut_end || start_pulse > point.pulse()) {
                            TransitionKind::Section
                        } else {
                            TransitionKind::Ramp
                        },
                        bend,
                        end.or(next.map(|next| next.rate())).map(|rate| rate.bpm()),
                    ),
                    Transition::Section { bend, end, .. } => {
                        (TransitionKind::Section, bend, Some(end.bpm()))
                    }
                };
                TempoSegment {
                    start_pulse,
                    end_pulse,
                    bpm: map.bpm_at_pulse(start_pulse),
                    transition,
                    bend,
                    end_bpm: end_bpm.map(|reached| {
                        if cut_end {
                            map.bpm_at_pulse(end_pulse)
                        } else {
                            reached
                        }
                    }),
                }
            })
            .collect();

        let bar_start = |bar| {
            map.bar_start(bar)
                .expect("a validated map starts every bar up to a pulse it locates")
        };
        let changes = map.meters();
        let first_bar = map.position(from_pulse).bar();
        let first_meter = changes.partition_point(|meter| meter.bar() <= first_bar) - 1;
        let last_meter = changes
            .partition_point(|meter| bar_start(meter.bar()) < through_pulse)
            .max(first_meter + 1);
        let end_meter = last_meter.min(first_meter + MAX_TIMING_ROWS);
        let meters = changes[first_meter..end_meter]
            .iter()
            .map(|meter| {
                let start_pulse = bar_start(meter.bar()).max(from_pulse);
                let bar = map.position(start_pulse).bar();
                MeterSegment {
                    bar,
                    start_pulse,
                    pulses_into_bar: start_pulse - bar_start(bar),
                    numerator: meter.numerator(),
                    denominator: meter.denominator(),
                }
            })
            .collect();

        Self {
            from_pulse,
            through_pulse,
            tempos,
            meters,
            truncated: end < last || end_meter < last_meter,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MusicScope {
    /// The tempo at the cursor, in quarter notes per minute.
    pub tempo_bpm: f64,
    #[serde(skip)]
    pub cursor_pulse: u64,
    /// The time signature at the cursor, sent as the request's `meter`.
    #[serde(skip)]
    pub meter: [u8; 2],
    /// The changes over `range`.
    pub timing: TimingSummary,
    pub range: Range<u64>,
    pub targets: Targets,
    pub clips: Vec<ToolId>,
    pub notes: Vec<ToolId>,
    pub locked_tracks: Vec<ToolId>,
    pub locked_clips: Vec<ToolId>,
    pub locked_events: Vec<ToolId>,
}

impl MusicScope {
    pub fn subject(&self) -> Subject {
        match self.targets {
            Targets::Mix => Subject::Mix,
            Targets::NewInstrument { .. } | Targets::Tracks(_) => Subject::Midi,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub calls: u8,
    pub output_tokens_per_call: u32,
    pub usd: Option<f64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            calls: MAX_MODEL_CALLS,
            output_tokens_per_call: MAX_OUTPUT_TOKENS,
            usd: None,
        }
    }
}

/// Supply only published maxima for the exact route and model, covering all token
/// price tiers. If another fee can apply or any maximum is unknown, use `None`.
#[derive(Debug, Clone, Copy)]
pub struct PublishedCostBounds {
    pub max_input_tokens: u32,
    pub max_output_tokens: u32,
    pub max_usd_per_token: f64,
}

#[derive(Clone)]
pub struct Connection {
    id: ConnectionId,
    generation: ConnectionGeneration,
    provider: ProviderId,
    model: String,
    endpoint: Option<String>,
    local: bool,
    native_tools: Support,
    pricing: Option<PublishedCostBounds>,
}

impl Connection {
    pub fn new(
        profile: &ConnectionProfile,
        generation: ConnectionGeneration,
        pricing: Option<PublishedCostBounds>,
    ) -> Result<Self, Error> {
        let model = profile
            .model
            .as_ref()
            .filter(|model| !model.trim().is_empty())
            .ok_or(Error::NoModel)?;
        Ok(Self {
            id: profile.id,
            generation,
            provider: profile.provider,
            model: model.clone(),
            endpoint: profile
                .base_url
                .clone()
                .or_else(|| profile.provider.default_local_url().map(str::to_owned)),
            local: profile.auth_method == crate::provider::AuthMethod::Local,
            native_tools: Support::Unknown,
            pricing,
        })
    }

    /// Use catalog capability for the selected model when it is known.
    pub fn with_native_tools(mut self, support: Support) -> Self {
        self.native_tools = support;
        self
    }

    fn same_connection(&self, other: &Self) -> bool {
        self.id == other.id && self.generation.matches(&other.generation)
    }

    fn charge(&self) -> Charge {
        match self.provider {
            _ if self.local => Charge::Local,
            ProviderId::Codex => Charge::Subscription,
            _ => Charge::PotentiallyBillable(self.pricing.and_then(|price| {
                let input = price.max_input_tokens;
                let output = price.max_output_tokens;
                (input > 0
                    && output > 0
                    && price.max_usd_per_token.is_finite()
                    && price.max_usd_per_token >= 0.)
                    .then(|| (f64::from(input) + f64::from(output)) * price.max_usd_per_token)
                    .map(round_cost_up)
                    .filter(|cost| cost.is_finite())
            })),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Charge {
    Local,
    Subscription,
    /// USD upper bound for the next call, or an undetermined bound.
    PotentiallyBillable(Option<f64>),
}

impl Charge {
    fn upper_bound(self) -> Option<f64> {
        match self {
            Self::Local => Some(0.),
            Self::Subscription => None,
            Self::PotentiallyBillable(bound) => bound,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentCategory {
    Request,
    ContinuedMessages,
    TempoMeterAndTargets,
    ScopedMidiAndMeasurements,
    TempoMeterAndRange,
    /// Includes the names of the channels.
    MixerAndAnalysis,
}

pub struct Disclosure<'a> {
    pub request_id: Uuid,
    pub provider: ProviderId,
    pub model: &'a str,
    /// The configured base URL for a compatible provider, for display only.
    pub endpoint: Option<&'a str>,
    pub music: &'a MusicScope,
    pub mode: PermissionMode,
    pub categories: &'a [ContentCategory],
    pub calls: u8,
    pub wall_time: Duration,
    /// `None` when the provider does not accept an output-token limit.
    pub output_tokens_per_call: Option<u32>,
    pub usd_limit: Option<f64>,
    pub charge: Charge,
}

/// Created by the owner only in response to Send on the matching disclosure.
#[derive(Debug, Clone, Copy)]
pub struct SendApproval {
    pub request_id: Uuid,
    pub accept_without_usd_limit: bool,
}

/// Private fields prevent a tool reply from supplying or replacing authority.
#[derive(Clone)]
pub struct RequestScope {
    id: Uuid,
    project: ProjectStamp,
    music: MusicScope,
    mode: PermissionMode,
    connection: Connection,
    limits: Limits,
}

impl RequestScope {
    pub fn id(&self) -> Uuid {
        self.id
    }
    pub fn project(&self) -> ProjectStamp {
        self.project
    }
    pub fn music(&self) -> &MusicScope {
        &self.music
    }
    pub fn mode(&self) -> PermissionMode {
        self.mode
    }
    pub fn connection_id(&self) -> ConnectionId {
        self.connection.id
    }
    pub fn provider(&self) -> ProviderId {
        self.connection.provider
    }
    pub fn model(&self) -> &str {
        &self.connection.model
    }
    pub fn limits(&self) -> Limits {
        self.limits
    }

    fn authorized(&self, current: ProjectStamp) -> bool {
        self.project.same_authority(current) && self.connection.generation.is_current()
    }
}

/// Only coordinator-produced turns can be nominated for continuation. The next
/// request still needs Send, and rechecks document and connection authority.
#[derive(Clone)]
pub struct ConversationTurn {
    scope: Arc<RequestScope>,
    request: Arc<str>,
    kind: ReplyKind,
    text: Arc<str>,
}

impl ConversationTurn {
    pub fn request_id(&self) -> Uuid {
        self.scope.id
    }
    pub fn kind(&self) -> ReplyKind {
        self.kind
    }
    pub fn text(&self) -> &str {
        &self.text
    }
}

#[derive(Debug, Serialize)]
pub struct ClipSummary {
    pub track_id: ToolId,
    pub clip_id: ToolId,
    pub start_pulse: u64,
    pub end_pulse: u64,
}

#[derive(Debug, Serialize)]
pub struct SessionSummary {
    pub clips: Vec<ClipSummary>,
}

#[derive(Debug, Serialize)]
pub struct MidiReadout {
    pub notes: Vec<NoteUpdate>,
    pub cc: Vec<CcUpdate>,
}

#[derive(Debug, Serialize)]
pub struct RangeMeasurement {
    pub frames: u64,
    pub rate_hz: u32,
    pub integrated_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
}

/// Host rejections are displayable without forwarding diagnostics or project names
/// to any provider. The owner can retain detailed local diagnostics separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("outside the approved scope")]
    OutsideScope,
    #[error("the requested project data is unavailable")]
    Unavailable,
    #[error("project validation rejected the proposal")]
    InvalidProposal,
}

pub trait Host {
    type Proposal;

    /// True only after the checkpoint for this request/base is stored in recovery.
    fn before_agent_saved(&self, scope: &RequestScope) -> bool;

    /// Read the captured base only. All reads must be checked against the scope;
    /// unapproved objects, ranges, media and names must be excluded.
    fn session_summary(&mut self, scope: &RequestScope) -> Result<SessionSummary, HostError>;
    fn read_midi(
        &mut self,
        scope: &RequestScope,
        query: &ReadMidi,
    ) -> Result<MidiReadout, HostError>;
    fn measure_range(
        &mut self,
        scope: &RequestScope,
        query: &MeasureRange,
    ) -> Result<RangeMeasurement, HostError>;

    /// Only for a scope whose targets are [`Targets::Mix`], which is what lets channel names out.
    fn read_mixer(&mut self, scope: &RequestScope) -> Result<MixerReadout, HostError>;
    fn analyze_mix(
        &mut self,
        scope: &RequestScope,
        query: &AnalyzeMix,
    ) -> Result<MixAnalysis, HostError>;

    /// Validate the whole batch against the frozen base in isolation. A host must
    /// never mutate its working song while servicing an Assistant tool.
    fn propose(
        &mut self,
        scope: &RequestScope,
        calls: &[ToolCall],
    ) -> Result<Self::Proposal, HostError>;
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("another Assistant request is active")]
    Busy,
    #[error("there is no request in this state")]
    NoRequest,
    #[error("the selected connection has no model")]
    NoModel,
    #[error("select a nonempty request and a valid musical scope")]
    InvalidScope,
    #[error("the request limits are invalid")]
    InvalidLimits,
    #[error("this continuation is not from the current document and connection")]
    InvalidContinuation,
    #[error("the current disclosure must be confirmed before sending")]
    ConfirmationRequired,
    #[error("the request's original document, connection or permissions are no longer active")]
    Unauthorized,
    #[error("the project changed; review against the current version")]
    NeedsReview,
    #[error("save the before-Agent recovery checkpoint before running Agent")]
    CheckpointRequired,
    #[error("the next call has no verified cost upper bound")]
    CostUndetermined,
    #[error("the next call could exceed the USD limit")]
    BudgetExceeded,
    #[error("the model call limit was reached")]
    CallLimit,
    #[error("the reply kind is not allowed in this permission mode")]
    ReplyNotAllowed,
    #[error("the selected model does not support native tools; choose another model or use Ask")]
    ToolsUnsupported,
    #[error("could not encode the approved request or verified tool results")]
    Encoding,
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    Provider(#[from] ProviderError),
}

pub trait Clock {
    fn now(&self) -> Instant;
}

#[derive(Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct UsageSummary {
    pub calls: u8,
    /// Token and reported cost totals cover these replies, not interrupted calls.
    pub reported_replies: u8,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reported_cost_usd: Option<f64>,
    /// Reported costs when available, otherwise conservative reservations.
    pub upper_cost_usd: Option<f64>,
}

pub struct Review<P> {
    scope: Arc<RequestScope>,
    basis: ProjectStamp,
    proposal: P,
    preview_cancel: CancellationToken,
    needs_review: bool,
}

impl<P> Review<P> {
    pub fn scope(&self) -> &RequestScope {
        &self.scope
    }
    pub fn basis(&self) -> ProjectStamp {
        self.basis
    }

    pub fn proposal(&self) -> &P {
        &self.proposal
    }
    pub fn preview_cancellation(&self) -> CancellationToken {
        self.preview_cancel.child_token()
    }
    pub fn needs_review(&self) -> bool {
        self.needs_review
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CallId(Uuid, u8);

#[must_use = "deliver the result to the originating coordinator"]
pub struct ModelCall {
    id: CallId,
    request: ModelRequest,
    stream: StreamMonitor,
    cancel: CancellationToken,
    generation: ConnectionGeneration,
}

impl ModelCall {
    pub fn cancellation(&self) -> CancellationToken {
        self.cancel.child_token()
    }
    /// Subscribe before starting a streaming call. Updates contain no model text.
    pub fn progress_updates(&self) -> StreamUpdates {
        self.stream.updates()
    }

    pub async fn complete(self, registry: &ProviderRegistry) -> ModelResult {
        let result = registry
            .complete_observed(
                self.request,
                &self.generation,
                self.cancel,
                Some(self.stream),
            )
            .await;
        ModelResult {
            id: self.id,
            result,
        }
    }
}

pub struct ModelResult {
    id: CallId,
    result: Result<ModelReply, ProviderError>,
}

struct Draft {
    mode: PermissionMode,
    request: Arc<str>,
    continued: Option<ConversationTurn>,
    scope: Option<Arc<RequestScope>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ReadData {
    Summary(SessionSummary),
    Midi {
        clip_id: ToolId,
        start_pulse: u64,
        end_pulse: u64,
        #[serde(flatten)]
        readout: MidiReadout,
    },
    Measurement {
        start_pulse: u64,
        end_pulse: u64,
        #[serde(flatten)]
        measurement: RangeMeasurement,
    },
    Mixer(MixerReadout),
    Mix {
        start_pulse: u64,
        end_pulse: u64,
        #[serde(flatten)]
        analysis: MixAnalysis,
    },
}

struct PendingReply {
    reply: ToolReply,
    continuation: Option<ModelMessage>,
}

struct Job {
    scope: Arc<RequestScope>,
    request: Arc<str>,
    messages: Vec<ModelMessage>,
    reads: Vec<(ToolCall, String)>,
    continued: bool,
    reply: Option<PendingReply>,
    budget: RequestBudget,
    stream: Option<StreamMonitor>,
    cancel: CancellationToken,
    usage: UsageSummary,
    cost_before_call: Option<f64>,
    completed: bool,
}

/// Keep one instance on each window, and deliver completions only to that owner.
/// No provider or project work runs on the owner until an explicit Send.
pub struct Coordinator<P, C = SystemClock> {
    clock: C,
    state: State,
    draft: Option<Draft>,
    job: Option<Job>,
    review: Option<Review<P>>,
    turn: Option<ConversationTurn>,
}

impl<P> Default for Coordinator<P> {
    fn default() -> Self {
        Self::with_clock(SystemClock)
    }
}

impl<P, C: Clock> Coordinator<P, C> {
    pub fn with_clock(clock: C) -> Self {
        Self {
            clock,
            state: State::Idle,
            draft: None,
            job: None,
            review: None,
            turn: None,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }
    pub fn review(&self) -> Option<&Review<P>> {
        self.review.as_ref()
    }
    pub fn turn(&self) -> Option<&ConversationTurn> {
        self.turn.as_ref()
    }
    pub fn pending_reply(&self) -> Option<&ToolReply> {
        Some(&self.job.as_ref()?.reply.as_ref()?.reply)
    }
    pub fn usage(&self) -> Option<UsageSummary> {
        Some(self.job.as_ref()?.usage)
    }

    pub fn begin(
        &mut self,
        mode: PermissionMode,
        request: String,
        continued: Option<ConversationTurn>,
    ) -> Result<(), Error> {
        if matches!(self.state, State::Running | State::Verifying) {
            return Err(Error::Busy);
        }
        if request.trim().is_empty() {
            return Err(Error::InvalidScope);
        }
        self.draft = Some(Draft {
            mode,
            request: Arc::from(request),
            continued,
            scope: None,
        });
        self.state = State::AwaitingScope;
        Ok(())
    }

    /// A Plan is display text, not an executable command. Start a new scope and
    /// obtain a fresh Send approval even if the user chooses to run that plan.
    pub fn run_plan(&mut self, plan: ConversationTurn, request: String) -> Result<(), Error> {
        if plan.kind != ReplyKind::Plan {
            return Err(Error::InvalidContinuation);
        }
        self.begin(PermissionMode::Agent, request, Some(plan))
    }

    pub fn set_scope(
        &mut self,
        project: ProjectStamp,
        music: MusicScope,
        connection: Connection,
        limits: Limits,
    ) -> Result<&RequestScope, Error> {
        let draft = self.draft.as_mut().ok_or(Error::NoRequest)?;
        // A failed reconfiguration must not authorize the previous disclosure.
        draft.scope = None;
        if music.range.is_empty()
            || !(music.tempo_bpm.is_finite() && music.tempo_bpm > 0.)
            || MeterChange::new(1, music.meter[0], music.meter[1]).is_err()
            // Nothing outside the disclosed range may be described.
            || music.timing.from_pulse != music.range.start
            || music.timing.through_pulse != music.range.end
            || matches!(music.targets, Targets::NewInstrument { tempo_bpm: Some(0) })
        {
            return Err(Error::InvalidScope);
        }
        if !(1..=MAX_MODEL_CALLS).contains(&limits.calls)
            || !(1..=MAX_OUTPUT_TOKENS).contains(&limits.output_tokens_per_call)
            || limits.usd.is_some_and(|usd| !usd.is_finite() || usd < 0.)
        {
            return Err(Error::InvalidLimits);
        }
        if !connection.generation.is_current() {
            return Err(Error::Unauthorized);
        }
        // Without tools the model would know nothing of the mix.
        if (draft.mode != PermissionMode::Ask || music.subject() == Subject::Mix)
            && connection.native_tools == Support::Unsupported
        {
            return Err(Error::ToolsUnsupported);
        }
        if draft.continued.as_ref().is_some_and(|turn| {
            !turn.scope.project.same_authority(project)
                || !turn.scope.connection.same_connection(&connection)
        }) {
            return Err(Error::InvalidContinuation);
        }
        let scope = draft.scope.insert(Arc::new(RequestScope {
            id: Uuid::new_v4(),
            project,
            music,
            connection,
            mode: draft.mode,
            limits,
        }));
        Ok(scope)
    }

    pub fn disclosure(&self) -> Option<Disclosure<'_>> {
        use ContentCategory as Content;
        let (scope, continued) = if let Some(draft) = &self.draft {
            (draft.scope.as_ref()?, draft.continued.is_some())
        } else {
            let job = self.job.as_ref()?;
            (&job.scope, job.continued)
        };
        let categories = match (scope.music.subject(), continued) {
            (Subject::Midi, true) => &[
                Content::Request,
                Content::ContinuedMessages,
                Content::TempoMeterAndTargets,
                Content::ScopedMidiAndMeasurements,
            ][..],
            (Subject::Midi, false) => &[
                Content::Request,
                Content::TempoMeterAndTargets,
                Content::ScopedMidiAndMeasurements,
            ],
            (Subject::Mix, true) => &[
                Content::Request,
                Content::ContinuedMessages,
                Content::TempoMeterAndRange,
                Content::MixerAndAnalysis,
            ],
            (Subject::Mix, false) => &[
                Content::Request,
                Content::TempoMeterAndRange,
                Content::MixerAndAnalysis,
            ],
        };
        Some(Disclosure {
            request_id: scope.id,
            provider: scope.provider(),
            model: scope.model(),
            endpoint: scope.connection.endpoint.as_deref(),
            music: &scope.music,
            mode: scope.mode,
            categories,
            calls: scope.limits.calls,
            wall_time: WALL_TIME,
            output_tokens_per_call: scope
                .provider()
                .can_limit_output_tokens()
                .then_some(scope.limits.output_tokens_per_call),
            usd_limit: scope.limits.usd,
            charge: scope.connection.charge(),
        })
    }

    pub fn send(
        &mut self,
        approval: SendApproval,
        current: ProjectStamp,
        host: &impl Host<Proposal = P>,
    ) -> Result<ModelCall, Error> {
        let draft = self.draft.as_ref().ok_or(Error::NoRequest)?;
        let scope = draft.scope.as_ref().ok_or(Error::InvalidScope)?;
        check_send(scope, approval, current, host)?;
        let payload = initial_payload(scope, &draft.request, draft.continued.as_ref())?;
        let mut job = Job {
            scope: scope.clone(),
            request: draft.request.clone(),
            messages: vec![ModelMessage::User { text: payload }],
            reads: Vec::new(),
            continued: draft.continued.is_some(),
            reply: None,
            budget: RequestBudget::new(WALL_TIME),
            stream: None,
            cancel: CancellationToken::new(),
            usage: UsageSummary {
                upper_cost_usd: Some(0.),
                ..UsageSummary::default()
            },
            cost_before_call: Some(0.),
            completed: false,
        };
        let call = job.next_call(self.clock.now())?;
        self.draft = None;
        self.job = Some(job);
        self.state = State::Running;
        Ok(call)
    }

    pub fn stream_progress(&self) -> Option<StreamProgress> {
        if self.state != State::Running {
            return None;
        }
        self.job
            .as_ref()?
            .stream
            .as_ref()
            .map(StreamMonitor::progress)
    }

    pub fn verification_deadline(&self) -> Option<Instant> {
        self.job
            .as_ref()?
            .budget
            .deadline()
            .map(|deadline| deadline.end)
    }

    /// Returns false for a result that no longer belongs to an active call.
    pub fn receive(&mut self, result: ModelResult, current: ProjectStamp) -> Result<bool, Error> {
        if self.state != State::Running {
            return Ok(false);
        }
        let job = self.job.as_mut().ok_or(Error::NoRequest)?;
        if job.call_id() != result.id {
            return Ok(false);
        }
        if !job.scope.authorized(current) {
            self.synchronize(current);
            return Ok(false);
        }
        let reply = (|| {
            // A delayed UI poll must not replace an already diagnosed transport
            // failure with a generic budget error. Late successful replies still expire.
            let model = result.result?;
            job.check_time(self.clock.now())?;
            job.record_usage(model.usage);
            let has_calls = !model.tool_calls.is_empty();
            if (model.finish_reason == FinishReason::ToolCalls) != has_calls
                || job.scope.connection.native_tools == Support::Unsupported && has_calls
            {
                return Err(Error::ReplyNotAllowed);
            }
            let reply = tools::parse_reply(
                model.text,
                &model.tool_calls,
                job.scope.music.subject(),
                job.scope.mode,
            )?;
            if job.scope.mode == PermissionMode::Plan && reply.kind == ReplyKind::Answer {
                return Err(Error::ReplyNotAllowed);
            }
            let continuation = if reply.kind == ReplyKind::Read {
                if model.tool_calls.iter().any(|call| job.messages.iter().any(|message| {
                    matches!(message, ModelMessage::ToolResult { call_id, .. } if *call_id == call.id)
                })) {
                    return Err(ToolError::DuplicateTarget.into());
                }
                Some(ModelMessage::Assistant {
                    text: String::new(),
                    tool_calls: model.tool_calls,
                    replay: model.replay,
                })
            } else {
                None
            };
            Ok(PendingReply {
                reply,
                continuation,
            })
        })();
        match reply {
            Ok(reply) => {
                job.reply = Some(reply);
                self.state = State::Verifying;
                Ok(true)
            }
            Err(error) => {
                self.fail();
                Err(error)
            }
        }
    }

    /// Process only a fully parsed batch and obtain the next call, if any. The
    /// host's proposal must be based on the captured song, not its working copy.
    pub fn verify(
        &mut self,
        current: ProjectStamp,
        host: &mut impl Host<Proposal = P>,
    ) -> Result<Option<ModelCall>, Error> {
        if self.state != State::Verifying {
            return Err(Error::NoRequest);
        }
        self.synchronize(current);
        if self.state != State::Verifying {
            return Err(Error::Unauthorized);
        }
        match self.verify_reply(current, host) {
            Ok(next) => Ok(next),
            Err(error) => {
                self.fail();
                Err(error)
            }
        }
    }

    fn verify_reply(
        &mut self,
        current: ProjectStamp,
        host: &mut impl Host<Proposal = P>,
    ) -> Result<Option<ModelCall>, Error> {
        let job = self.job.as_mut().ok_or(Error::NoRequest)?;
        job.check_time(self.clock.now())?;
        let PendingReply {
            reply,
            continuation,
        } = job.reply.take().ok_or(Error::NoRequest)?;
        let needs_review = job.scope.project.revision != current.revision;
        match reply.kind {
            ReplyKind::Read if !needs_review => {
                job.check_next_call(self.clock.now())?;
                job.read_tools(
                    host,
                    &self.clock,
                    reply.calls,
                    continuation.ok_or(Error::NoRequest)?,
                )?;
                let call = job.next_call(self.clock.now())?;
                self.state = State::Running;
                return Ok(Some(call));
            }
            ReplyKind::Proposal => {
                check_checkpoint(&job.scope, host)?;
                let proposal = host.propose(&job.scope, &reply.calls)?;
                job.check_time(self.clock.now())?;
                if !job.scope.authorized(current) {
                    return Err(Error::Unauthorized);
                }
                if let Some(previous) = self.review.take() {
                    previous.preview_cancel.cancel();
                }
                let preview_cancel = CancellationToken::new();
                if needs_review {
                    preview_cancel.cancel();
                }
                self.review = Some(Review {
                    scope: job.scope.clone(),
                    basis: job.scope.project,
                    proposal,
                    preview_cancel,
                    needs_review,
                });
            }
            _ => {}
        }
        // A stale read reply is quarantined, but never run against a newer song.
        self.turn = Some(ConversationTurn {
            scope: job.scope.clone(),
            request: job.request.clone(),
            kind: reply.kind,
            text: Arc::from(reply.text),
        });
        job.completed = true;
        job.cancel.cancel();
        job.messages = Vec::new();
        job.reads = Vec::new();
        self.state = match &self.review {
            _ if needs_review => State::NeedsReview,
            Some(review) if review.needs_review => State::NeedsReview,
            Some(_) => State::Review,
            None => State::Idle,
        };
        Ok(None)
    }

    /// Call when the live project stamp or selected connection changes. A change
    /// in revision alone quarantines verified data instead of throwing it away.
    pub fn synchronize(&mut self, current: ProjectStamp) {
        if let Some(draft) = &mut self.draft
            && draft
                .scope
                .as_ref()
                .is_some_and(|scope| !scope.authorized(current))
        {
            draft.scope = None;
        }
        if self
            .turn
            .as_ref()
            .is_some_and(|turn| !turn.scope.authorized(current))
        {
            self.turn = None;
        }
        if self
            .job
            .as_ref()
            .is_some_and(|job| !job.scope.authorized(current))
        {
            if let Some(job) = self.job.take() {
                job.cancel.cancel();
            }
            if matches!(self.state, State::Running | State::Verifying) {
                self.state = State::Stopped;
            }
        }
        if self
            .review
            .as_ref()
            .is_some_and(|review| !review.scope.authorized(current))
        {
            if let Some(review) = self.review.take() {
                review.preview_cancel.cancel();
            }
            if matches!(self.state, State::Review | State::NeedsReview) {
                self.state = State::Discarded;
            }
        }
        if let Some(review) = &mut self.review
            && review.basis.revision != current.revision
        {
            review.needs_review = true;
            review.preview_cancel.cancel();
            if self.state == State::Review {
                self.state = State::NeedsReview;
            }
        }
    }

    pub fn stop(&mut self) {
        if let Some(job) = &mut self.job {
            job.cancel.cancel();
            job.reply = None;
        }
        if let Some(review) = &self.review {
            review.preview_cancel.cancel();
        }
        self.draft = None;
        self.state = State::Stopped;
    }

    pub fn discard(&mut self) {
        self.stop();
        self.review = None;
        self.job = None;
        self.state = State::Discarded;
    }

    /// Retry only an unfinished request with explicit approval. Its original
    /// deadline, attempts (including interrupted sends) and verified reads count.
    pub fn retry(
        &mut self,
        approval: SendApproval,
        current: ProjectStamp,
        host: &impl Host<Proposal = P>,
    ) -> Result<ModelCall, Error> {
        if !matches!(self.state, State::Stopped | State::Failed) {
            return Err(Error::Busy);
        }
        let job = self
            .job
            .as_mut()
            .filter(|job| !job.completed)
            .ok_or(Error::NoRequest)?;
        check_send(&job.scope, approval, current, host)?;
        job.check_next_call(self.clock.now())?;
        job.cancel = CancellationToken::new();
        let call = job.next_call(self.clock.now())?;
        self.state = State::Running;
        Ok(call)
    }

    /// Rebase must inspect both the old and new working song in the project host.
    /// A success does not carry over the previous preview or listening approval.
    pub fn revalidate_review(
        &mut self,
        current: ProjectStamp,
        rebase: impl FnOnce(&RequestScope, &P) -> Result<P, HostError>,
    ) -> Result<(), Error> {
        self.synchronize(current);
        if matches!(
            self.state,
            State::Running | State::Verifying | State::AwaitingScope
        ) {
            return Err(Error::Busy);
        }
        let review = self.review.as_mut().ok_or(Error::NoRequest)?;
        if review.needs_review {
            let proposal = rebase(&review.scope, &review.proposal)?;
            review.basis = current;
            review.proposal = proposal;
            review.needs_review = false;
        }
        review.preview_cancel.cancel();
        review.preview_cancel = CancellationToken::new();
        self.state = State::Review;
        Ok(())
    }

    /// Report a successful project-side approval. This does not apply any music.
    pub fn mark_applied(&mut self, request_id: Uuid, current: ProjectStamp) -> Result<(), Error> {
        if self.state != State::Review {
            return Err(Error::NoRequest);
        }
        let review = self
            .review
            .as_ref()
            .filter(|review| review.scope.id == request_id)
            .ok_or(Error::NoRequest)?;
        if !review.scope.authorized(current) {
            return Err(Error::Unauthorized);
        }
        review.preview_cancel.cancel();
        self.review = None;
        self.state = State::Applied;
        Ok(())
    }

    fn fail(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.cancel();
        }
        self.state = State::Failed;
    }
}

impl<P, C> Drop for Coordinator<P, C> {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.cancel();
        }
        if let Some(review) = &self.review {
            review.preview_cancel.cancel();
        }
    }
}

fn check_send<P>(
    scope: &RequestScope,
    approval: SendApproval,
    current: ProjectStamp,
    host: &impl Host<Proposal = P>,
) -> Result<(), Error> {
    if approval.request_id != scope.id {
        return Err(Error::ConfirmationRequired);
    }
    if !scope.authorized(current) {
        return Err(Error::Unauthorized);
    }
    if scope.project.revision != current.revision {
        return Err(Error::NeedsReview);
    }
    let charge = scope.connection.charge();
    if !matches!(charge, Charge::Local)
        && scope.limits.usd.is_none()
        && !approval.accept_without_usd_limit
    {
        return Err(Error::ConfirmationRequired);
    }
    check_checkpoint(scope, host)
}

fn check_checkpoint<P>(scope: &RequestScope, host: &impl Host<Proposal = P>) -> Result<(), Error> {
    if scope.mode == PermissionMode::Agent && !host.before_agent_saved(scope) {
        return Err(Error::CheckpointRequired);
    }
    Ok(())
}

fn initial_payload(
    scope: &RequestScope,
    request: &str,
    continued: Option<&ConversationTurn>,
) -> Result<String, Error> {
    #[derive(Serialize)]
    struct Payload<'a> {
        mode: PermissionMode,
        request: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        continued: Option<[&'a str; 2]>,
        meter: [u8; 2],
        music: &'a MusicScope,
    }

    serde_json::to_string(&Payload {
        mode: scope.mode,
        request,
        continued: continued.map(|turn| [turn.request.as_ref(), turn.text.as_ref()]),
        meter: scope.music.meter,
        music: &scope.music,
    })
    .map_err(|_| Error::Encoding)
}

impl Job {
    fn call_id(&self) -> CallId {
        CallId(self.scope.id, self.usage.calls)
    }

    fn check_time(&self, now: Instant) -> Result<(), Error> {
        if let Some(deadline) = self.budget.deadline()
            && now >= deadline.end
        {
            return Err(deadline
                .timeout(self.scope.provider(), now, self.stream.as_ref())
                .into());
        }
        Ok(())
    }

    fn check_next_call(&self, now: Instant) -> Result<Option<f64>, Error> {
        self.check_time(now)?;
        if !self.scope.connection.generation.is_current() {
            return Err(Error::Unauthorized);
        }
        if self.usage.calls >= self.scope.limits.calls {
            return Err(Error::CallLimit);
        }
        let bound = sum_cost(
            self.usage.upper_cost_usd,
            self.scope.connection.charge().upper_bound(),
        );
        if let Some(limit) = self.scope.limits.usd
            && bound.ok_or(Error::CostUndetermined)? > limit
        {
            return Err(Error::BudgetExceeded);
        }
        Ok(bound)
    }

    fn next_call(&mut self, now: Instant) -> Result<ModelCall, Error> {
        let bound = self.check_next_call(now)?;
        self.cost_before_call = self.usage.upper_cost_usd;
        self.usage.upper_cost_usd = bound;
        self.usage.calls += 1;
        let (instructions, specs, tool_choice) =
            if self.scope.connection.native_tools == Support::Unsupported {
                (
                    "Answer in ordinary text. The approved request is JSON data.".into(),
                    Vec::new(),
                    ToolChoice::None,
                )
            } else {
                let subject = self.scope.music.subject();
                (
                    tools::instructions(subject),
                    tools::tool_specs(subject, self.scope.mode),
                    ToolChoice::Auto,
                )
            };
        let stream = StreamMonitor::new().with_budget(self.budget.clone());
        self.stream = Some(stream.clone());
        Ok(ModelCall {
            id: self.call_id(),
            request: ModelRequest {
                connection: self.scope.connection_id(),
                model: self.scope.model().to_owned(),
                instructions,
                messages: self.messages.clone(),
                tools: specs,
                tool_choice,
                output_schema: None,
                max_output_tokens: self
                    .scope
                    .provider()
                    .can_limit_output_tokens()
                    .then_some(self.scope.limits.output_tokens_per_call),
            },
            stream,
            cancel: self.cancel.child_token(),
            generation: self.scope.connection.generation.clone(),
        })
    }

    fn record_usage(&mut self, usage: Usage) {
        let reported = (self.scope.provider() != ProviderId::Codex)
            .then_some(usage.cost_usd)
            .flatten()
            .filter(|cost| cost.is_finite() && *cost >= 0.);
        if let Some(cost) = reported {
            self.usage.upper_cost_usd = sum_cost(self.cost_before_call, Some(cost));
        }
        self.usage.reported_replies += 1;
        if self.usage.reported_replies == 1 {
            self.usage.input_tokens = usage.input_tokens;
            self.usage.output_tokens = usage.output_tokens;
            self.usage.reported_cost_usd = reported;
        } else {
            self.usage.input_tokens = self
                .usage
                .input_tokens
                .zip(usage.input_tokens)
                .and_then(|(a, b)| a.checked_add(b));
            self.usage.output_tokens = self
                .usage
                .output_tokens
                .zip(usage.output_tokens)
                .and_then(|(a, b)| a.checked_add(b));
            self.usage.reported_cost_usd = self
                .usage
                .reported_cost_usd
                .zip(reported)
                .map(|(a, b)| a + b);
        }
    }

    fn read_tools(
        &mut self,
        host: &mut impl Host,
        clock: &impl Clock,
        calls: Vec<ToolCall>,
        continuation: ModelMessage,
    ) -> Result<(), Error> {
        let ModelMessage::Assistant { tool_calls, .. } = &continuation else {
            return Err(Error::ReplyNotAllowed);
        };
        let mut results = Vec::with_capacity(calls.len());
        for (call, native) in calls.into_iter().zip(tool_calls) {
            if let Some((_, output_json)) = self.reads.iter().find(|(known, _)| *known == call) {
                results.push(ModelMessage::ToolResult {
                    call_id: native.id.clone(),
                    output_json: output_json.clone(),
                });
                continue;
            }
            self.check_time(clock.now())?;
            if !self.scope.connection.generation.is_current() {
                return Err(Error::Unauthorized);
            }
            let data = match &call {
                ToolCall::SessionSummary => ReadData::Summary(host.session_summary(&self.scope)?),
                ToolCall::ReadMidi(query) => ReadData::Midi {
                    clip_id: query.clip_id,
                    start_pulse: query.start_pulse,
                    end_pulse: query.end_pulse,
                    readout: host.read_midi(&self.scope, query)?,
                },
                ToolCall::MeasureRange(query) => ReadData::Measurement {
                    start_pulse: query.start_pulse,
                    end_pulse: query.end_pulse,
                    measurement: host.measure_range(&self.scope, query)?,
                },
                ToolCall::ReadMixer => ReadData::Mixer(host.read_mixer(&self.scope)?),
                ToolCall::AnalyzeMix(query) => ReadData::Mix {
                    start_pulse: query.start_pulse,
                    end_pulse: query.end_pulse,
                    analysis: host.analyze_mix(&self.scope, query)?,
                },
                _ => return Err(Error::ReplyNotAllowed),
            };
            let output_json = serde_json::to_string(&data).map_err(|_| Error::Encoding)?;
            results.push(ModelMessage::ToolResult {
                call_id: native.id.clone(),
                output_json: output_json.clone(),
            });
            // Retries and repeated reads use this frozen result, not the working song.
            self.reads.push((call, output_json));
        }
        self.messages.push(continuation);
        self.messages.extend(results);
        Ok(())
    }
}

fn sum_cost(left: Option<f64>, right: Option<f64>) -> Option<f64> {
    let (left, right) = left.zip(right)?;
    let cost = if left == 0. || right == 0. {
        left + right
    } else {
        round_cost_up(left + right)
    };
    cost.is_finite().then_some(cost)
}

fn round_cost_up(cost: f64) -> f64 {
    if cost == 0. { 0. } else { cost.next_up() }
}

#[cfg(test)]
mod tests;
