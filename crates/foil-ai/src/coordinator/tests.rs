use std::cell::Cell;

use foil_project::session::Session;
use serde_json::{Value, json};

use super::*;
use crate::provider::{Action, AuthMethod, FinishReason, RegistryOptions};

struct TestClock(Cell<Instant>);

impl TestClock {
    fn advance(&self, time: Duration) {
        self.0.set(self.now() + time);
    }
}

impl Clock for TestClock {
    fn now(&self) -> Instant {
        self.0.get()
    }
}

#[derive(Default)]
struct FakeHost {
    checkpoint: Option<Uuid>,
    read_count: usize,
    proposals: usize,
    title: String,
    media_path: String,
}

impl Host for FakeHost {
    type Proposal = ProjectStamp;

    fn before_agent_saved(&self, scope: &RequestScope) -> bool {
        self.checkpoint == Some(scope.id())
    }

    fn session_summary(&mut self, _scope: &RequestScope) -> Result<SessionSummary, HostError> {
        self.read_count += 1;
        Ok(SessionSummary {
            clips: vec![ClipSummary {
                track_id: ToolId(12),
                clip_id: ToolId(39),
                start_pulse: 720,
                end_pulse: 1920,
            }],
        })
    }

    fn read_midi(
        &mut self,
        _scope: &RequestScope,
        _query: &ReadMidi,
    ) -> Result<MidiReadout, HostError> {
        self.read_count += 1;
        Ok(MidiReadout {
            notes: Vec::new(),
            cc: Vec::new(),
        })
    }

    fn measure_range(
        &mut self,
        _scope: &RequestScope,
        _query: &MeasureRange,
    ) -> Result<RangeMeasurement, HostError> {
        self.read_count += 1;
        Ok(RangeMeasurement {
            frames: 48_000,
            rate_hz: 48_000,
            integrated_lufs: Some(-12.),
            true_peak_dbtp: None,
        })
    }

    fn propose(
        &mut self,
        scope: &RequestScope,
        _calls: &[ToolCall],
    ) -> Result<ProjectStamp, HostError> {
        self.proposals += 1;
        Ok(scope.project())
    }
}

#[derive(Default)]
struct FakeProvider(Vec<String>);

impl FakeProvider {
    fn reply(&mut self, call: ModelCall, contents: Value) -> ModelResult {
        self.0.push(call.request.text);
        ModelResult {
            id: call.id,
            result: Ok(ModelReply {
                text: contents.to_string(),
                usage: Usage {
                    input_tokens: Some(100),
                    output_tokens: Some(20),
                    cost_usd: None,
                },
                finish_reason: FinishReason::Completed,
            }),
        }
    }

    fn failed(&mut self, call: ModelCall) -> ModelResult {
        self.0.push(call.request.text);
        ModelResult {
            id: call.id,
            result: Err(ProviderError::new(ProviderId::Ollama, Action::Retry)),
        }
    }
}

struct Fixture {
    ui: Coordinator<ProjectStamp, TestClock>,
    provider: FakeProvider,
    host: FakeHost,
    current: ProjectStamp,
    approval: SendApproval,
    registry: ProviderRegistry,
}

fn configure_provider(provider: ProviderId) -> (ProviderRegistry, ConnectionProfile) {
    let method = match provider {
        ProviderId::Ollama => AuthMethod::Local,
        ProviderId::Codex => AuthMethod::CodexLogin,
        _ => AuthMethod::ApiKey,
    };
    let mut profile =
        ConnectionProfile::new(provider, "My private connection label".into(), method);
    profile.model = Some("test-text-model".into());
    let registry =
        ProviderRegistry::new(vec![profile.clone()], RegistryOptions::default()).unwrap();
    (registry, profile)
}

fn context() -> MusicScope {
    MusicScope {
        tempo_bpm: 92,
        cursor_pulse: 0,
        range: 0..30_720,
        targets: Targets::Tracks(vec![ToolId(12)]),
        clips: vec![ToolId(39)],
        notes: Vec::new(),
        locked_tracks: Vec::new(),
        locked_clips: Vec::new(),
        locked_events: vec![ToolId(58)],
    }
}

impl Fixture {
    fn new(
        mode: PermissionMode,
        provider: ProviderId,
        cost: Option<PublishedCostBounds>,
        usd: Option<f64>,
    ) -> Self {
        let clock = TestClock(Cell::new(Instant::now()));
        let mut ui = Coordinator::with_clock(clock);
        let (registry, profile) = configure_provider(provider);
        let generation = registry.connection_generation(profile.id).unwrap();
        let connection = Connection::new(&profile, generation, cost).unwrap();
        let song = Session::empty();
        let current = ProjectStamp {
            window_generation: 17,
            document_id: song.versions().project_id(),
            origin: song.origin(),
            branch: song.versions().active_branch(),
            revision: song.revision(),
            permissions_generation: 6,
        };
        ui.begin(mode, "A quieter phrase in B-flat".into(), None)
            .unwrap();
        ui.set_scope(
            current,
            context(),
            connection,
            Limits {
                usd,
                ..Limits::default()
            },
        )
        .unwrap();
        let approval = SendApproval {
            request_id: ui.disclosure().unwrap().request_id,
            accept_without_usd_limit: true,
        };
        Self {
            ui,
            provider: FakeProvider::default(),
            current,
            approval,
            registry,
            host: FakeHost {
                title: "Private Track Name".into(),
                media_path: "/private/source.wav".into(),
                ..FakeHost::default()
            },
        }
    }

    fn local(mode: PermissionMode) -> Self {
        Self::new(mode, ProviderId::Ollama, None, None)
    }
    fn send(&mut self) -> ModelCall {
        self.ui
            .send(self.approval, self.current, &self.host)
            .unwrap()
    }

    fn accept(&mut self, call: ModelCall, reply: Value) -> Result<Option<ModelCall>, Error> {
        assert!(
            self.ui
                .receive(self.provider.reply(call, reply), self.current)?
        );
        self.ui.verify(self.current, &mut self.host)
    }
}

fn reads() -> Value {
    json!({"kind":"read", "text":"", "calls":[{"name":"session_summary","arguments_json":"{}"}]})
}

fn proposal() -> Value {
    json!({"kind":"proposal","text":"Quieter phrase","calls":[{
        "name":"add_midi_clip", "arguments_json":json!({"track_id":"12","start_pulse":1920,"length_pulses":960,
            "notes":[{"channel":0,"pitch":60,"start_pulse":1920,"duration_pulses":960,"velocity":50}],"cc":[]}).to_string()
    }]})
}

#[test]
fn coordinator_read_only_modes_reject_writes_before_any_tool_or_further_send() {
    for mode in [
        PermissionMode::Ask,
        PermissionMode::Plan,
        PermissionMode::Review,
    ] {
        let mut f = Fixture::local(mode);
        let call = f.send();
        assert!(matches!(
            f.accept(call, proposal()),
            Err(Error::Tool(ToolError::PermissionDenied(_)))
        ));
        assert_eq!(f.ui.state(), State::Failed);
        assert_eq!(f.provider.0.len(), 1);
        assert_eq!(f.host.proposals + f.host.read_count, 0);
        assert!(f.ui.review().is_none());
    }
}

#[test]
fn coordinator_rejects_a_bad_second_command_before_the_first_executes() {
    let mut f = Fixture::local(PermissionMode::Agent);
    f.host.checkpoint = Some(f.approval.request_id);
    let call = f.send();
    let mut reply = proposal();
    reply["calls"].as_array_mut().unwrap().push(
        json!({"name":"edit_midi","arguments_json":"{\"clip_id\":\"39\",\"path\":\"/bad\"}"}),
    );
    assert!(matches!(
        f.accept(call, reply),
        Err(Error::Tool(ToolError::InvalidArguments(_)))
    ));
    assert_eq!(f.host.proposals, 0);
    assert_eq!(f.provider.0.len(), 1);
}

#[test]
fn coordinator_enforces_budget_before_each_call() {
    let price = PublishedCostBounds {
        max_input_tokens: 100,
        max_output_tokens: 50,
        max_usd_per_token: 0.01,
    };
    let mut no_first = Fixture::new(
        PermissionMode::Ask,
        ProviderId::OpenAi,
        Some(price),
        Some(1.),
    );
    assert!(matches!(
        no_first
            .ui
            .send(no_first.approval, no_first.current, &no_first.host),
        Err(Error::BudgetExceeded)
    ));
    assert!(no_first.ui.usage().is_none());

    let mut no_second = Fixture::new(
        PermissionMode::Ask,
        ProviderId::OpenAi,
        Some(price),
        Some(2.),
    );
    let call = no_second.send();
    assert!(matches!(
        no_second.accept(call, reads()),
        Err(Error::BudgetExceeded)
    ));
    assert_eq!(no_second.provider.0.len(), 1);
    assert_eq!(no_second.host.read_count, 0);
}

#[test]
fn coordinator_refuses_unknown_cost_with_budget_and_requires_unbounded_confirmation() {
    let mut f = Fixture::new(PermissionMode::Ask, ProviderId::OpenAi, None, Some(5.));
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::CostUndetermined)
    ));
    let mut f = Fixture::new(PermissionMode::Ask, ProviderId::Codex, None, None);
    let disclosure = f.ui.disclosure().unwrap();
    assert_eq!(disclosure.charge, Charge::Subscription);
    assert_eq!(disclosure.output_tokens_per_call, None);
    f.approval.accept_without_usd_limit = false;
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::ConfirmationRequired)
    ));
    f.approval.accept_without_usd_limit = true;
    let call = f.send();
    let mut result = f
        .provider
        .reply(call, json!({"kind":"answer","text":"Okay","calls":[]}));
    result.result.as_mut().unwrap().usage.cost_usd = Some(0.);
    f.ui.receive(result, f.current).unwrap();
    f.ui.verify(f.current, &mut f.host).unwrap();
    assert_eq!(f.ui.usage().unwrap().reported_cost_usd, None);
}

#[test]
fn coordinator_stop_permission_revoke_and_disconnect_ignore_late_replies() {
    for interrupt in ["stop", "permission", "disconnect", "discard", "replacement"] {
        let mut f = Fixture::local(PermissionMode::Agent);
        f.host.checkpoint = Some(f.approval.request_id);
        let call = f.send();
        let cancel = call.cancellation();
        match interrupt {
            "stop" => f.ui.stop(),
            "permission" => f.current.permissions_generation += 1,
            "disconnect" => drop(f.registry),
            "discard" => f.ui.discard(),
            _ => f.current.origin += 1,
        }
        let result = f.provider.reply(call, proposal());
        assert!(!f.ui.receive(result, f.current).unwrap());
        assert!(cancel.is_cancelled());
        assert!(f.ui.review().is_none());
        assert_eq!(f.host.proposals, 0);
    }
}

#[test]
fn coordinator_revision_change_quarantines_the_original_proposal_and_restarts_preview_on_rebase() {
    let mut f = Fixture::local(PermissionMode::Agent);
    f.host.checkpoint = Some(f.approval.request_id);
    let call = f.send();
    let original = f.current;
    f.current.revision += 1;
    assert!(f.accept(call, proposal()).unwrap().is_none());
    assert_eq!(f.ui.state(), State::NeedsReview);
    let review = f.ui.review().unwrap();
    assert!(review.needs_review());
    assert!(review.preview_cancellation().is_cancelled());
    assert_eq!(*review.proposal(), original);
    f.ui.revalidate_review(f.current, |scope, _proposal| {
        assert_eq!(scope.project(), original);
        Ok(f.current)
    })
    .unwrap();
    assert_eq!(f.ui.state(), State::Review);
    let preview = f.ui.review().unwrap().preview_cancellation();
    assert!(!preview.is_cancelled());
    f.ui.stop();
    assert!(preview.is_cancelled());
    assert_eq!(*f.ui.review().unwrap().proposal(), f.current);
    f.ui.discard();
    assert!(f.ui.review().is_none());
}

#[test]
fn coordinator_run_plan_requires_a_new_disclosure_and_checkpoint() {
    let mut f = Fixture::local(PermissionMode::Plan);
    let first = f.send();
    f.accept(
        first,
        json!({"kind":"plan","text":"Reduce velocity on the first note.","calls":[]}),
    )
    .unwrap();
    let plan = f.ui.turn().unwrap().clone();
    f.ui.run_plan(plan, "Run that plan".into()).unwrap();
    let profile = f.registry.connections().unwrap().remove(0);
    let generation = f.registry.connection_generation(profile.id).unwrap();
    let connection = Connection::new(&profile, generation, None).unwrap();
    let scope =
        f.ui.set_scope(f.current, context(), connection, Limits::default())
            .unwrap();
    let new_request = scope.id();
    assert_ne!(new_request, f.approval.request_id);
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::ConfirmationRequired)
    ));
    f.approval.request_id = new_request;
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::CheckpointRequired)
    ));
    f.host.checkpoint = Some(new_request);
    let second = f.send();
    assert!(
        second
            .request
            .text
            .contains("Reduce velocity on the first note.")
    );
    f.accept(second, proposal()).unwrap();
    assert_eq!(f.ui.review().unwrap().scope().id(), new_request);
}

#[tokio::test]
async fn coordinator_expired_dispatch_does_not_contact_provider() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let mut call = f.send();
    call.deadline = Instant::now() - Duration::from_secs(1);
    let reply = call.complete(&f.registry).await;
    assert_eq!(reply.result.unwrap_err().action, Action::TimedOut);
}

#[test]
fn coordinator_caps_model_calls_and_reuses_verified_reads() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let mut call = f.send();
    for _ in 1..MAX_MODEL_CALLS {
        call = f.accept(call, reads()).unwrap().unwrap();
    }
    assert!(matches!(f.accept(call, reads()), Err(Error::CallLimit)));
    assert_eq!(f.provider.0.len(), usize::from(MAX_MODEL_CALLS));
    assert_eq!(f.host.read_count, 1);
}

#[test]
fn coordinator_uses_one_180_second_deadline_across_calls() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let first = f.send();
    f.ui.clock.advance(Duration::from_secs(179));
    let second = f.accept(first, reads()).unwrap().unwrap();
    assert_eq!(second.deadline(), f.ui.clock.now() + Duration::from_secs(1));
    f.ui.clock.advance(Duration::from_secs(1));
    assert!(matches!(f.accept(second, reads()), Err(Error::TimedOut)));
    assert!(matches!(
        f.ui.retry(f.approval, f.current, &f.host),
        Err(Error::TimedOut)
    ));
    assert_eq!(f.provider.0.len(), 2);
}

#[test]
fn coordinator_requires_the_request_checkpoint_before_agent_execution() {
    let mut f = Fixture::local(PermissionMode::Agent);
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::CheckpointRequired)
    ));
    assert!(f.ui.usage().is_none());
    f.host.checkpoint = Some(f.approval.request_id);
    let call = f.send();
    f.host.checkpoint = None;
    assert!(matches!(
        f.accept(call, proposal()),
        Err(Error::CheckpointRequired)
    ));
    assert_eq!(f.host.proposals, 0);
}

#[test]
fn coordinator_sends_only_the_user_request_scoped_numbers_and_verified_results() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let first = f.send();
    let mut reply = reads();
    reply["text"] = json!("unverified model text that must not be echoed");
    let second = f.accept(first, reply).unwrap().unwrap();
    f.accept(
        second,
        json!({"kind":"answer","text":"There is one clip.","calls":[]}),
    )
    .unwrap();
    assert!(f.provider.0[0].contains("A quieter phrase in B-flat"));
    assert!(f.provider.0[1].contains("\"track_id\":\"12\",\"clip_id\":\"39\""));
    for payload in &f.provider.0 {
        for forbidden in [
            &f.host.title,
            &f.host.media_path,
            &f.current.document_id.to_string(),
            "My private connection label",
            "unverified model text",
        ] {
            assert!(
                !payload.contains(forbidden),
                "unexpected context: {forbidden}"
            );
        }
    }
    let turn = f.ui.turn().unwrap().clone();
    f.ui.begin(PermissionMode::Ask, "What comes next?".into(), Some(turn))
        .unwrap();
    let (other, profile) = configure_provider(ProviderId::Ollama);
    let generation = other.connection_generation(profile.id).unwrap();
    let connection = Connection::new(&profile, generation, None).unwrap();
    assert!(matches!(
        f.ui.set_scope(f.current, context(), connection, Limits::default()),
        Err(Error::InvalidContinuation)
    ));
    assert!(f.ui.disclosure().is_none());
}

#[test]
fn coordinator_explicit_retry_never_reexecutes_a_completed_read_or_accepts_old_replies() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let first = f.send();
    let second = f.accept(first, reads()).unwrap().unwrap();
    let old = second.id;
    let failure = f.provider.failed(second);
    assert!(matches!(
        f.ui.receive(failure, f.current),
        Err(Error::Provider(_))
    ));
    let third = f.ui.retry(f.approval, f.current, &f.host).unwrap();
    assert!(third.request.text.contains("\"clip_id\":\"39\""));
    let late = ModelResult {
        id: old,
        result: Err(ProviderError::new(ProviderId::Ollama, Action::Retry)),
    };
    assert!(!f.ui.receive(late, f.current).unwrap());
    let fourth = f.accept(third, reads()).unwrap().unwrap();
    f.accept(fourth, json!({"kind":"answer","text":"Done","calls":[]}))
        .unwrap();
    assert_eq!(f.ui.turn().unwrap().request_id(), f.approval.request_id);
    assert_eq!(f.host.read_count, 1);
}
